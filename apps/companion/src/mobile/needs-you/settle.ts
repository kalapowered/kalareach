import { useCallback, useLayoutEffect, useRef, useState } from 'react'

/**
 * How long the answers of the sheet's foot stand still before they take a press, in milliseconds.
 * A tap that comes after the one that opened the request, or that follows a button which has just
 * drawn new answers where it stood, is not an answer to something the person has read. 500 ms clears
 * the platforms' double-tap windows (300 ms on Android, about 350 ms on iOS), as the rule of the
 * first launch's question about notifications does.
 */
export const ANSWERS_SETTLE_MS = 500

/**
 * The clock of the answers of one sheet. They settle `ANSWERS_SETTLE_MS` after the clock is started,
 * and a press counts only if it began after that moment (`began`, on the clock that `CommitButton`
 * reads: the browser's own stamp of the pointer's press, of the key's going down, or of a click that
 * no press led to), so a press that began before it answers nothing, whatever the pointer then does
 * and however late the page got to the press. `settled` says where the clock stands, for what is
 * drawn and for what waits on it.
 *
 * The clock starts at the first drawing and again at each change of `causes`: the one list, kept by
 * the caller, of everything that moves an answer under a finger or gives the person a new thing to
 * read. Its entries are compared as the text they make, so each is a boolean, a number or a string.
 */
export function useSettling(causes: readonly (boolean | number | string | null)[]): {
  readonly settled: boolean
  readonly takes: (began: number) => boolean
} {
  const key = JSON.stringify(causes)
  const [settled, setSettled] = useState(false)
  // A change of the list takes the answers off 'settled' in the render that sees it, so nothing is
  // drawn as standing still for a moment under a new cause.
  const [seen, setSeen] = useState(key)
  if (seen !== key) {
    setSeen(key)
    setSettled(false)
  }
  // The moment from which a press counts; null while the answers have not stood still.
  const from = useRef<number | null>(null)

  useLayoutEffect(() => {
    from.current = null
    const timer = setTimeout(() => {
      from.current = performance.now()
      setSettled(true)
    }, ANSWERS_SETTLE_MS)
    return () => {
      clearTimeout(timer)
    }
  }, [key])

  const takes = useCallback((began: number) => from.current !== null && began >= from.current, [])
  return { settled, takes }
}
