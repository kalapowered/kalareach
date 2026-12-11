/**
 * Which view a session shows.
 *
 * Both views are always offered, and the conversation comes first. The rule is one function of two
 * things: the person's press of the switch, and the route that opened the screen. The press wins and
 * holds for the life of the screen; no choice is kept across visits. Without a press the route's view
 * is shown, and without a route the conversation. Nothing the host says moves the view: what the
 * conversation shows in each state is the screen's own business, not the rule's.
 *
 * The kept output is not a view of the switch. It is a flag over the view that the person came from,
 * and leaving it returns to that view.
 */

import { useCallback, useState } from 'react'

/** The two views the switch chooses between. */
export type View = 'semantic' | 'terminal'

/** What the view rule is given. */
export interface ViewInput {
  /** The view the route into the screen names. Only the terminal can be named. */
  readonly route: 'terminal' | undefined
  /** The view the person chose with the switch, or null. */
  readonly pressed: View | null
}

/** The view to show: the person's press, else the route, else the conversation. */
export function chooseView({ route, pressed }: ViewInput): View {
  return pressed ?? route ?? 'semantic'
}

/** What a screen is told of its views. */
export interface SessionView {
  readonly view: View
  /** Whether the kept output is open over the view. */
  readonly output: boolean
  /** Shows `next`, leaving the output if it is open. */
  readonly change: (next: View) => void
  readonly openOutput: () => void
  readonly closeOutput: () => void
}

/** Holds the person's choice of one screen. */
export function useSessionView(route: 'terminal' | undefined): SessionView {
  const [pressed, setPressed] = useState<View | null>(null)
  const [output, setOutput] = useState(false)

  const change = useCallback((next: View) => {
    setPressed(next)
    setOutput(false)
  }, [])
  const openOutput = useCallback(() => {
    setOutput(true)
  }, [])
  const closeOutput = useCallback(() => {
    setOutput(false)
  }, [])

  return { view: chooseView({ route, pressed }), output, change, openOutput, closeOutput }
}
