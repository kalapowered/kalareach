import { useLayoutEffect, type ReactNode } from 'react'

/**
 * Draws nothing. Placed among the answers that a sheet's foot shows, it says once, in the commit that
 * draws them, that they have just come: the sheet then starts again the time that they must stand
 * still before a press takes one.
 */
export function AnswersStood({ onStood }: { readonly onStood: () => void }): ReactNode {
  useLayoutEffect(() => {
    onStood()
  }, [onStood])
  return null
}
