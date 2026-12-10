/**
 * What the sheet watches for the answers of its foot: the changes that move an answer under a finger,
 * or that give the person something new to read, and that no frame of the answer's own place shows. The
 * sheet of a request and the sheet of a link item each list these among the causes that start the
 * settle clock again (`settle.ts`).
 */

import { useEffect, useState, type RefObject } from 'react'

import { prefersReducedMotion } from '../../motion'

/**
 * How many times the sheet's own motion has ended with the sheet at rest over the screen: its arrival,
 * and again each arrival after a reopen, and each return to rest after a drag. The motion is the
 * sheet's (`data-presentation` on its element reads `here` once it has come to rest). With reduced
 * motion nothing moves by itself, and the first drawing is the arrival: no end is counted.
 */
export function useMotionEnds(host: RefObject<HTMLElement | null>): number {
  const [ends, setEnds] = useState(0)
  useEffect(() => {
    const sheet = host.current?.closest<HTMLElement>('.sheet') ?? null
    if (sheet === null || prefersReducedMotion()) return
    const watch = new MutationObserver(() => {
      if (sheet.getAttribute('data-presentation') === 'here') setEnds((count) => count + 1)
    })
    watch.observe(sheet, { attributes: true, attributeFilter: ['data-presentation'] })
    return () => {
      watch.disconnect()
    }
  }, [host])
  return ends
}

/**
 * How many times the room that a person sees has changed: a turn of the phone and a change of the
 * window's or the visual viewport's size, which the keyboard's coming and going also makes.
 */
export function useRoomChanges(): number {
  const [changes, setChanges] = useState(0)
  useEffect(() => {
    const changed = () => {
      setChanges((count) => count + 1)
    }
    window.addEventListener('resize', changed)
    window.addEventListener('orientationchange', changed)
    window.visualViewport?.addEventListener('resize', changed)
    return () => {
      window.removeEventListener('resize', changed)
      window.removeEventListener('orientationchange', changed)
      window.visualViewport?.removeEventListener('resize', changed)
    }
  }, [])
  return changes
}

/**
 * How many times the application has come back to the foreground: each time the page becomes visible
 * again after it was hidden. A press that began while the application was away, or as it returned, is
 * not an answer to what the person was reading before they left.
 */
export function useForegroundReturns(): number {
  const [returns, setReturns] = useState(0)
  useEffect(() => {
    const back = () => {
      if (document.visibilityState === 'visible') setReturns((count) => count + 1)
    }
    document.addEventListener('visibilitychange', back)
    return () => {
      document.removeEventListener('visibilitychange', back)
    }
  }, [])
  return returns
}

/** The document's font size as it resolves now. */
function documentTextSize(): string {
  return getComputedStyle(document.documentElement).fontSize
}

/**
 * The size of the page's text, as the document's own font size says it: the system's scale is written
 * to the document's style and the browser's own setting moves the size it resolves to, and the window
 * is resized by a browser zoom.
 */
export function useTextSize(): string {
  const [size, setSize] = useState(documentTextSize)
  useEffect(() => {
    const changed = () => {
      setSize(documentTextSize())
    }
    const watch = new MutationObserver(changed)
    watch.observe(document.documentElement, { attributes: true, attributeFilter: ['style', 'class'] })
    window.addEventListener('resize', changed)
    return () => {
      watch.disconnect()
      window.removeEventListener('resize', changed)
    }
  }, [])
  return size
}
