import { useLayoutEffect } from 'react'

let holds = 0

/** A held sheet must keep its parent screen until the operation finishes. */
export function useReviewHold(held: boolean): void {
  useLayoutEffect(() => {
    if (!held) return
    holds++
    return () => {
      holds--
    }
  }, [held])
}

export function sheetsHeld(): boolean {
  return holds > 0
}
