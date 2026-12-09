/**
 * Which view a session shows, and whether it offers the switch between its two views.
 *
 * The rule is one function of what the screen knows: a press, the route that opened the screen, the
 * view already decided, whether the host serves a conversation, whether that is settled, and whether
 * the agent is bound. The first view the rule gives is frozen, so a later answer only changes whether
 * the switch is offered and never the view that is shown. The switch, once offered, stays for the
 * life of the screen: the end of the agent and a retry of the opening both leave it where it is.
 *
 * The kept output is not a view of the switch. It is a flag over the view that the person came from,
 * and leaving it returns to that view.
 */

import { useCallback, useState } from 'react'

import type { Served } from './served'

/** The two views the switch chooses between. */
export type View = 'semantic' | 'terminal'

/**
 * Whether the session offers a conversation view. It is the host's own answer that it serves one.
 * Remove the `|| bound` term when the bundled Codex package's release that routes the agent's
 * words is in the build: a bound agent is then no longer taken to have a conversation.
 */
export function showsChat(served: Served, bound: boolean): boolean {
  return served === 'served' || bound
}

/** What the view rule is given. */
export interface ViewInput {
  /** The view the route into the screen names. Only the terminal can be named. */
  readonly route: 'terminal' | undefined
  /** The view the person chose with the switch, or null. */
  readonly pressed: View | null
  /** The first view the rule gave, or null before it gave one. */
  readonly decided: View | null
  readonly served: Served
  /** Whether the host's answer is settled, and the first decision may be made. */
  readonly settled: boolean
  /** Whether the session's agent is bound to a conversation. */
  readonly bound: boolean
}

/** The view to show, or null while the first decision waits. */
export function chooseView({ route, pressed, decided, served, settled, bound }: ViewInput): View | null {
  if (pressed !== null) return pressed
  if (route !== undefined) return route
  if (decided !== null) return decided
  if (!settled) return null
  return showsChat(served, bound) ? 'semantic' : 'terminal'
}

/** What a screen is told of its views. */
export interface SessionView {
  /** The view to show, or null while the first decision waits. */
  readonly view: View | null
  /** Whether the switch row is drawn. */
  readonly showsSwitch: boolean
  /** Whether the kept output is open over the view. */
  readonly output: boolean
  /** Shows `next`, leaving the output if it is open. */
  readonly change: (next: View) => void
  readonly openOutput: () => void
  readonly closeOutput: () => void
}

/** Holds the person's choices and the first decision of one screen. */
export function useSessionView(
  route: 'terminal' | undefined,
  served: Served,
  settled: boolean,
  bound: boolean
): SessionView {
  const [pressed, setPressed] = useState<View | null>(null)
  const [decided, setDecided] = useState<View | null>(null)
  const [offered, setOffered] = useState(false)
  const [output, setOutput] = useState(false)

  const view = chooseView({ route, pressed, decided, served, settled, bound })
  // Each of these is set at most once, while the screen is drawn, and never taken back.
  if (view !== null && decided === null) setDecided(view)
  // Chat is never shown with no way to the terminal, whatever took the screen there.
  const wanted = view !== null && (showsChat(served, bound) || view === 'semantic')
  if (wanted && !offered) setOffered(true)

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

  return { view, showsSwitch: offered || wanted, output, change, openOutput, closeOutput }
}
