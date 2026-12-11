import { useLayoutEffect, useRef, useState, type RefObject } from 'react'

import { frameOfElement } from '../../components/resting'
import { LINK_HOST } from './press'
import { fitRoom, hasLayout, TOLERANCE } from './room'

/**
 * Whether the block that commits fits the room: 'fits' where it stands at the sheet's lower edge, and
 * the scroll goes by above it; 'scrolls' where it is the last part of the scroll, after the request.
 */
export type Fit = 'fits' | 'scrolls'

/** The child of the sheet that holds the block, or null where the sheet has none yet. */
function blockOf(sheet: HTMLElement): HTMLElement | null {
  return Array.from(sheet.children).find(
    (child): child is HTMLElement => child instanceof HTMLElement && child.classList.contains('dialog-footer')
  ) ?? null
}

/**
 * What the room must still hold above the block where the body draws no request, for the sheet to be
 * worth keeping its form: the grip, one row of the head (the close control with the head's padding), and
 * one line of the body with the body's padding around it.
 */
function floorOf(sheet: HTMLElement): number {
  const grip = sheet.querySelector<HTMLElement>(':scope > .sheet-grip')
  const header = sheet.querySelector<HTMLElement>(':scope > .dialog-header')
  const body = sheet.querySelector<HTMLElement>(':scope > .dialog-body')
  const pixels = (value: string) => Number.parseFloat(value) || 0
  let head = 0
  if (header !== null) {
    const style = getComputedStyle(header)
    const close = header.querySelector<HTMLElement>('[data-sheet-close]')
    const row = (close?.offsetHeight ?? 0) + pixels(style.paddingTop) + pixels(style.paddingBottom)
    head = Math.min(header.offsetHeight, row)
  }
  let padding = 0
  if (body !== null) {
    const style = getComputedStyle(body)
    padding = pixels(style.paddingTop) + pixels(style.paddingBottom)
  }
  const line = pixels(getComputedStyle(sheet).getPropertyValue('--nu-line'))
  return (grip?.offsetHeight ?? 0) + head + padding + line
}

/**
 * Where the lower edge of what the request must show above the block lies, from the top of the sheet's
 * scroll: the grip, the head, the body's padding and whatever the body holds above it (the count line of a
 * request among several, with its gap), all as drawn when the sheet takes its form, so it follows the text
 * size and the size of the head. For an approval or a question that is the request's first line. For a link
 * it is the bottom of the host's frame, where the last line and its registrable domain end, read as the
 * press guard reads it (`frameOfElement`): the host is seen only above the block (`roomOfPart`), so the form
 * that leaves the block over it is not chosen, and the fit never takes a form at a height where the guard
 * finds the host under the block. This has one limit: the fit reads the block's height in whole pixels, so in
 * a band under half a pixel of height it takes the form that fits where the guard still finds the host under
 * the block. There the guard refuses the first press and scrolls, and the next press passes, so nothing opens
 * unseen. For that to
 * stand whole above the block when the sheet opens, the room must hold this and the block. Null where the
 * body draws no request (it has ended, or nothing is held): `floorOf` is the least it keeps then.
 */
function shownEnd(sheet: HTMLElement): number | null {
  const heading = sheet.querySelector<HTMLElement>(
    `[data-testid="approval"] h3, [data-testid="question-text"], ${LINK_HOST}`
  )
  if (heading === null) return null
  const range = document.createRange()
  range.selectNodeContents(heading)
  const lines = Array.from(range.getClientRects())
  const first = lines[0]
  if (first === undefined) return null
  const end = heading.matches(LINK_HOST) ? frameOfElement(heading).bottom : first.bottom
  return end - (sheet.getBoundingClientRect().top - sheet.scrollTop)
}

/**
 * The block's own height at its real width (its padding and the safe area in it) against the room, less
 * what must stand above it: the request's first line, or a link's whole host, whole, as the sheet opens.
 * The block has the same rectangle in both states, so this measure does not change with the state that it
 * chooses.
 */
function decide(sheet: HTMLElement): Fit {
  const block = blockOf(sheet)
  if (block === null || !hasLayout()) return 'fits'
  return formFor(block.offsetHeight, shownEnd(sheet) ?? floorOf(sheet), fitRoom(sheet))
}

/**
 * The form for a block of this height with this much of the sheet above it, in this room: 'fits' where the two
 * together come to no more than the room, within the declared tolerance.
 */
export function formFor(block: number, above: number, room: number): Fit {
  return block + above <= room + TOLERANCE ? 'fits' : 'scrolls'
}

/**
 * The custom property on the sheet that holds the block's own height as it is drawn. Where the block sticks
 * at the sheet's lower edge, each control of the body keeps a scroll margin at its end of this height, so
 * that a control that focus or a scroll to the nearest edge brings into view rests above the block and not
 * under it.
 */
const BLOCK_HEIGHT = '--nu-block'

/** Keeps the block's height in `BLOCK_HEIGHT`; a sheet with no block, or a page with no layout, holds none. */
function keepBlockHeight(sheet: HTMLElement): void {
  const block = blockOf(sheet)
  if (block === null || !hasLayout()) sheet.style.removeProperty(BLOCK_HEIGHT)
  else sheet.style.setProperty(BLOCK_HEIGHT, `${String(block.getBoundingClientRect().height)}px`)
}

/**
 * What the form rests on, as a key: the request that the sheet holds, how many times the sheet has been
 * opened, the text size, the head's height (a question's asker joins the head after the request), the
 * block's own height (answers arrive or change their shape) and the room (a turn of the phone, the
 * keyboard, the visual viewport). The block has the same height in both forms, and the head and the room
 * do not depend on the form, so deciding the form never changes the key. What the body holds above or
 * below the request (the banner of a failed read, the count line, a message of the app) is not in it.
 */
function keyOf(sheet: HTMLElement, held: string | null, opens: number, textSize: string): string {
  const block = blockOf(sheet)
  if (block === null || !hasLayout()) return ''
  const head = sheet.querySelector<HTMLElement>(':scope > .dialog-header')
  return JSON.stringify({
    held,
    opens,
    textSize,
    head: head?.offsetHeight ?? 0,
    block: block.offsetHeight,
    room: fitRoom(sheet)
  })
}

/**
 * The state of the block that commits, read from the sheet that holds `host`. The form is decided when a
 * request is first drawn in the open sheet, and decided again only where the key (`keyOf`) differs from the
 * one it was last decided from: a change of the request, an opening of the sheet, the text size, the
 * head's or the block's height, or the room. Content that comes above or below the request alone never
 * changes the form: the block keeps its place while one request stands, and the request's first line may
 * slide under it until the person scrolls, as after any scroll of the body where the block fits. A sheet
 * that opens with a banner already above the request counts it, and keeps that form when the banner goes.
 * The key is read again when the sheet or any part of it (the head, the body, the block) changes size, the
 * window or the visual viewport does, the document's style (the keyboard's measure and the system's text
 * scale) or class does, and when the request, the opening or `textSize` changes. Each read also keeps the
 * block's height in `BLOCK_HEIGHT`, so that property follows every one of those changes.
 */
export function useBlockFit(
  host: RefObject<HTMLElement | null>,
  held: string | null,
  opens: number,
  textSize: string
): Fit {
  const [fit, setFit] = useState<Fit>('fits')
  // The key that the form was last decided from; it outlives the effect's runs.
  const decidedFrom = useRef<string | null>(null)
  useLayoutEffect(() => {
    const sheet = host.current?.closest<HTMLElement>('.sheet') ?? null
    if (sheet === null) return
    const read = () => {
      const key = keyOf(sheet, held, opens, textSize)
      if (key !== decidedFrom.current) {
        decidedFrom.current = key
        setFit(decide(sheet))
      }
      keepBlockHeight(sheet)
    }
    read()
    const resized = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(read)
    resized?.observe(sheet)
    // Each part of the sheet: a head that grows, or a block whose answers arrive or change shape, changes the
    // key while the sheet itself, at its greatest height, keeps its size.
    for (const part of Array.from(sheet.children)) resized?.observe(part)
    window.addEventListener('resize', read)
    window.visualViewport?.addEventListener('resize', read)
    const root = new MutationObserver(read)
    root.observe(document.documentElement, { attributes: true, attributeFilter: ['style', 'class'] })
    return () => {
      window.removeEventListener('resize', read)
      window.visualViewport?.removeEventListener('resize', read)
      root.disconnect()
      resized?.disconnect()
      sheet.style.removeProperty(BLOCK_HEIGHT)
    }
  }, [host, held, opens, textSize])
  return fit
}
