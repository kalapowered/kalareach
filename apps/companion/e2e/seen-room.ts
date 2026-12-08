/**
 * The room that a person sees in the phone's answer sheet, for the specs that measure the sheet's parts
 * against what a finger can reach. The sheet is one scroll, so a part that is out of view is brought into
 * view by the sheet's own scroll and by nothing else. The definition is the page's own, apart from the
 * product's: the visual viewport at its offsets, the part of the layout viewport above the keyboard's
 * strip, the sheet's inner clip, the grip that sticks over its top, and, for a part outside the block that
 * commits, the block where it sticks at the sheet's lower edge. A rectangle is whole if no edge lies out
 * of the room by more than a pixel.
 */

import type { Page } from '@playwright/test'

/** What the helpers that `defineSeenRoom` puts on `window` are called. */
export interface SeenRoom {
  /** The room that a person sees for this part of the sheet. */
  readonly room: (element: Element) => { readonly left: number; readonly top: number; readonly right: number; readonly bottom: number }
  /** Whether a rectangle that belongs to the element lies whole inside its room. */
  readonly inside: (at: { readonly left: number; readonly top: number; readonly right: number; readonly bottom: number }, element: Element) => boolean
  /** Whether the element is whole inside its room, with a size. */
  readonly whole: (element: Element) => boolean
  /** Whether a finger at the element's centre finds the element. */
  readonly found: (element: Element) => boolean
  /** Scrolls the sheet, and nothing else, until the element's centre is the room's centre. */
  readonly reach: (element: Element) => void
  /** The scroll of the sheet's body and of the page: neither of them is a scroll that a person has. */
  readonly scrolled: () => { readonly body: number; readonly page: number }
}

/** The sheet, its body and the page after a measure: only the sheet's own scroll may have moved. */
export const NOT_SCROLLED = { body: 0, page: 0 }

/** Defines the helpers in the page, once the sheet is drawn. */
export async function defineSeenRoom(page: Page): Promise<void> {
  await page.evaluate(() => {
    const room = (element: Element) => {
      const viewport = window.visualViewport
      let left = viewport?.offsetLeft ?? 0
      let top = viewport?.offsetTop ?? 0
      let right = left + (viewport?.width ?? window.innerWidth)
      let bottom = top + (viewport?.height ?? window.innerHeight)
      const style = getComputedStyle(document.documentElement)
      const taken = Number.parseFloat(style.getPropertyValue('--keyboard')) || 0
      const panned = Number.parseFloat(style.getPropertyValue('--pan')) || 0
      bottom = Math.min(bottom, window.innerHeight - Math.max(0, taken - panned))
      const sheet = document.querySelector<HTMLElement>('.sheet')
      const grip = document.querySelector<HTMLElement>('.sheet-grip')
      if (sheet === null || grip === null) throw new Error('the sheet is not drawn')
      const box = sheet.getBoundingClientRect()
      left = Math.max(left, box.left + sheet.clientLeft)
      right = Math.min(right, box.left + sheet.clientLeft + sheet.clientWidth)
      top = Math.max(top, grip.getBoundingClientRect().bottom)
      bottom = Math.min(bottom, box.top + sheet.clientTop + sheet.clientHeight)
      // The block that commits sticks over the lower part of what goes by under it, where it fits.
      const block = document.querySelector<HTMLElement>('.dialog-footer')
      if (block !== null && getComputedStyle(block).position === 'sticky' && !block.contains(element)) {
        bottom = Math.min(bottom, block.getBoundingClientRect().top)
      }
      // The safety sentence sticks at the top edge of what is seen while any answer of its block is in view,
      // and covers what goes by under it: a part of the block under it is out of the room that a person sees.
      // The room's top moves down by the sentence's height, which is its bottom where it is stuck; where it
      // stands in its place below the room, its bottom would put the room's top below the room's bottom.
      const sentence = document.querySelector<HTMLElement>('[data-testid="approval-authority"]')
      if (
        sentence !== null &&
        block !== null &&
        block.contains(element) &&
        !sentence.contains(element) &&
        getComputedStyle(sentence).position === 'sticky'
      ) {
        top += sentence.getBoundingClientRect().height
      }
      return { left, top, right, bottom }
    }
    const inside = (at: { left: number; top: number; right: number; bottom: number }, element: Element): boolean => {
      const seen = room(element)
      return (
        at.right - at.left > 0 &&
        at.bottom - at.top > 0 &&
        at.left >= seen.left - 1 &&
        at.top >= seen.top - 1 &&
        at.right <= seen.right + 1 &&
        at.bottom <= seen.bottom + 1
      )
    }
    const seen = {
      room,
      inside,
      whole: (element: Element) => inside(element.getBoundingClientRect(), element),
      found: (element: Element) => {
        const at = element.getBoundingClientRect()
        const hit = document.elementFromPoint(at.left + at.width / 2, at.top + at.height / 2)
        return hit !== null && element.contains(hit)
      },
      reach: (element: Element) => {
        const sheet = document.querySelector<HTMLElement>('.sheet')
        if (sheet === null) throw new Error('the sheet is not drawn')
        const view = room(element)
        const at = element.getBoundingClientRect()
        if (at.top < view.top - 1 || at.bottom > view.bottom + 1) {
          sheet.scrollTop += (at.top + at.bottom) / 2 - (view.top + view.bottom) / 2
        }
      },
      scrolled: () => ({
        body: document.querySelector<HTMLElement>('.sheet .dialog-body')?.scrollTop ?? Number.NaN,
        page: document.scrollingElement?.scrollTop ?? Number.NaN
      })
    } satisfies SeenRoom
    Object.assign(window, { seen })
  })
}
