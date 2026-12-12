import type { ReactNode } from 'react'

import { Segmented } from '../../components/ui'
import type { View } from './view'

/** The switch's two choices, in the order they are drawn. */
const OPTIONS: readonly { readonly value: View; readonly label: string }[] = [
  { value: 'semantic', label: 'Chat' },
  { value: 'terminal', label: 'Terminal' }
]

/**
 * The switch between a session's two views, for the slot at the top of its body. The row is the
 * same in both views and is not drawn again at a change: the view that is shown is only its value,
 * so the focus that an arrow key moved stays on it.
 */
export function ViewSwitch({
  view,
  onChange
}: {
  readonly view: View
  readonly onChange: (next: View) => void
}): ReactNode {
  return <Segmented label="Session view" value={view} onChange={onChange} options={OPTIONS} />
}

/**
 * Puts the focus on the tab of `view` in the switch's slot `row`, where an arrow key's change of view leaves
 * it: a view that is shown by another act than the switch's own takes the focus there too, since the control
 * that held it goes with the view that it was in.
 */
export function focusViewTab(row: HTMLElement | null, view: View): void {
  viewTab(row, view)?.focus({ preventScroll: true })
}

/** The tab of `view` in the switch's slot `row`, or null where the slot is not drawn. */
export function viewTab(row: HTMLElement | null, view: View): HTMLElement | null {
  const tabs = row?.querySelectorAll<HTMLElement>('[role="tab"]')
  return tabs?.[OPTIONS.findIndex((option) => option.value === view)] ?? null
}
