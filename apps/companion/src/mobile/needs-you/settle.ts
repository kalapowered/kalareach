import { useCallback, useEffect, useRef, useState } from 'react'

/**
 * How long the answers of the sheet's foot stand still before they take a press, in milliseconds.
 * A tap that comes after the one that opened the request, or that follows a button which has just
 * drawn new answers where it stood, is not an answer to something the person has read. 500 ms clears
 * the platforms' double-tap windows (300 ms on Android, about 350 ms on iOS), as the rule of the
 * first launch's question about notifications does.
 */
export const ANSWERS_SETTLE_MS = 500

/**
 * The clock of the answers of one sheet. They settle `ANSWERS_SETTLE_MS` after the clock is started
 * or restarted, and a press counts only if it began after that moment (`began`, on the clock that
 * `CommitButton` reads: the time of the pointer's press, of the key's going down, or of a click that
 * no press led to), so a press that began before it answers nothing, whatever the pointer then does.
 * `settled` says where the clock stands, for what is drawn and for what waits on it.
 */
export function useSettling(): {
  readonly settled: boolean
  readonly takes: (began: number) => boolean
  readonly restart: () => void
} {
  const [settled, setSettled] = useState(false)
  // The moment from which a press counts; null while the answers have not stood still.
  const from = useRef<number | null>(null)
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)

  const restart = useCallback(() => {
    from.current = null
    setSettled(false)
    clearTimeout(timer.current)
    timer.current = setTimeout(() => {
      from.current = performance.now()
      setSettled(true)
    }, ANSWERS_SETTLE_MS)
  }, [])

  useEffect(
    () => () => {
      clearTimeout(timer.current)
    },
    []
  )

  const takes = useCallback((began: number) => from.current !== null && began >= from.current, [])
  return { settled, takes, restart }
}
