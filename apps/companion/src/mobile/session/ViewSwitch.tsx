import type { ReactNode } from 'react'

import { Segmented } from '../../components/ui'
import type { View } from './view'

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
  return (
    <Segmented
      label="Session view"
      value={view}
      onChange={onChange}
      options={[
        { value: 'semantic', label: 'Chat' },
        { value: 'terminal', label: 'Terminal' }
      ]}
    />
  )
}
