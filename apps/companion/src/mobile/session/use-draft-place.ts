import { useCallback, useLayoutEffect, useRef, type RefObject } from 'react'

/** Keep the active Chat field in view when a draft refresh adds a file above it. */
export function useDraftPlace(field: RefObject<HTMLTextAreaElement | null>, watching: boolean, files: number) {
  const remember = useRef<(() => void) | null>(null)
  const restore = useRef<(() => void) | null>(null)

  useLayoutEffect(() => {
    if (!watching) return
    const area = field.current
    const main = area?.closest<HTMLElement>('.m-main')
    if (!area || !main) return

    // A pan can cancel the pointer while the finger is still down. Leave the reader
    // where they chose to scroll, even if the movement ends before the reply.
    const pointers = new Set<number>()
    let moved = false
    const down = (event: PointerEvent) => pointers.add(event.pointerId)
    const up = (event: PointerEvent) => pointers.delete(event.pointerId)
    const scroll = () => {
      moved = true
    }
    const following = () => !moved && pointers.size === 0 && area === document.activeElement
    remember.current = () => {
      if (!following()) return
      const before = area.getBoundingClientRect()
      const view = main.getBoundingClientRect()
      if (before.height === 0 || before.top < view.top - 0.5 || before.bottom > view.bottom + 0.5) return
      const top = main.scrollTop
      restore.current = () => {
        if (!following() || main.scrollTop !== top) return
        const after = area.getBoundingClientRect()
        if (after.bottom > main.getBoundingClientRect().bottom + 0.5) main.scrollTop += after.top - before.top
      }
    }
    window.addEventListener('pointerdown', down, true)
    window.addEventListener('pointerup', up, true)
    window.addEventListener('pointercancel', up, true)
    main.addEventListener('wheel', scroll, { passive: true })
    main.addEventListener('touchmove', scroll, { passive: true })
    return () => {
      window.removeEventListener('pointerdown', down, true)
      window.removeEventListener('pointerup', up, true)
      window.removeEventListener('pointercancel', up, true)
      main.removeEventListener('wheel', scroll)
      main.removeEventListener('touchmove', scroll)
      remember.current = null
      restore.current = null
    }
  }, [field, watching])

  useLayoutEffect(() => {
    restore.current?.()
    restore.current = null
  }, [files])

  return useCallback(() => remember.current?.(), [])
}
