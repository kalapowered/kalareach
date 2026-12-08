import { useLayoutEffect, type ReactNode } from 'react'

/**
 * Draws nothing. Placed among the answers that a sheet's foot shows, it tells the sheet, in the commit
 * that draws them, which shape they have, and tells it again with `null` when they go. The sheet keeps
 * what it is told in the list of what starts the time again that they must stand still before a press
 * takes one: that they have come back after they were away, and that their shape has changed while
 * they stayed. Told in one commit, a request's answers that are replaced by another's say `null` and
 * then their shape, and the sheet is left with the shape alone.
 */
export function AnswersStood({
  shape,
  onShown
}: {
  readonly shape: string
  readonly onShown: (shape: string | null) => void
}): ReactNode {
  useLayoutEffect(() => {
    onShown(shape)
    return () => {
      onShown(null)
    }
  }, [shape, onShown])
  return null
}
