import { useLayoutEffect, useState, type RefObject } from 'react'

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
 * Where the lower edge of the request's first line lies, from the top of the sheet's scroll: the grip, the
 * head, the body's padding and whatever the body holds above that line (the count line of a request among
 * several, with its gap), all as drawn, so it follows the text size and the size of the head. For the first
 * line to stand whole above the block when the sheet opens, the room must hold this and the block. Null
 * where the body draws no request (it has ended, or nothing is held): `floorOf` is the least it keeps then.
 */
function firstLineEnd(sheet: HTMLElement): number | null {
  const heading = sheet.querySelector<HTMLElement>('[data-testid="approval"] h3, [data-testid="question-text"]')
  if (heading === null) return null
  const range = document.createRange()
  range.selectNodeContents(heading)
  const line = range.getClientRects()[0]
  if (line === undefined) return null
  return line.bottom - (sheet.getBoundingClientRect().top - sheet.scrollTop)
}

/**
 * The block's own height at its real width (its padding and the safe area in it) against the room, less
 * what must stand above it: the request's first line, whole, as the sheet opens. The block has the same
 * rectangle in both states, so this measure does not change with the state that it chooses.
 */
function decide(sheet: HTMLElement): Fit {
  const block = blockOf(sheet)
  if (block === null || !hasLayout()) return 'fits'
  return formFor(block.offsetHeight, firstLineEnd(sheet) ?? floorOf(sheet), fitRoom(sheet))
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
 * The state of the block that commits, read from the sheet that holds `host`. It is read again when the
 * sheet or any part of it (the head, the body, the block) changes size, the window or the visual viewport does, the document's style (the
 * keyboard's measure and the system's text scale) or class does, and when `textSize` changes. Each read
 * also keeps the block's height in `BLOCK_HEIGHT`, so that property follows every one of those changes.
 */
export function useBlockFit(host: RefObject<HTMLElement | null>, textSize: string): Fit {
  const [fit, setFit] = useState<Fit>('fits')
  useLayoutEffect(() => {
    const sheet = host.current?.closest<HTMLElement>('.sheet') ?? null
    if (sheet === null) return
    const read = () => {
      setFit(decide(sheet))
      keepBlockHeight(sheet)
    }
    read()
    const resized = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(read)
    resized?.observe(sheet)
    // Each part of the sheet: a count line that comes or goes, or a head that grows, moves the request's first
    // line while the sheet itself, at its greatest height, keeps its size.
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
  }, [host, textSize])
  return fit
}
