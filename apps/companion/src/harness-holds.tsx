/**
 * A page for the browser cases of two surfaces that hold one part.
 *
 * `useModalSurface` supports two open surfaces, and no path of the product opens two over the same
 * part, so a case that wants the web view's own `inert` attribute under two holds opens them here:
 * one part that the page makes inert by its own rule, two surfaces that hold it, and a control for
 * each. Only `harness.tsx` imports this file, so it is in the test bundle and in no bundle that ships.
 */

import { useRef, useState, type ReactNode, type RefObject } from 'react'

import { useModalSurface } from './components/ui'

function Holder({
  name,
  open,
  part
}: {
  readonly name: string
  readonly open: boolean
  readonly part: RefObject<HTMLElement | null>
}): ReactNode {
  const surface = useRef<HTMLDivElement | null>(null)
  useModalSurface(surface, open, () => undefined, { inactive: [part] })
  return open ? (
    <div ref={surface} role="dialog" aria-label={name} data-holder={name}>
      <button type="button">{name}</button>
    </div>
  ) : null
}

export function HoldsFixture(): ReactNode {
  const part = useRef<HTMLElement | null>(null)
  const [narrow, setNarrow] = useState(false)
  const [first, setFirst] = useState(false)
  const [second, setSecond] = useState(false)
  return (
    <main data-kr-holds-fixture="">
      <aside ref={part} data-part="" inert={narrow}>
        The part that the page makes inert, and that two surfaces hold
      </aside>
      <button type="button" data-switch="narrow" aria-pressed={narrow} onClick={() => setNarrow((was) => !was)}>
        The page’s own rule
      </button>
      <button type="button" data-switch="first" aria-pressed={first} onClick={() => setFirst((was) => !was)}>
        The first surface
      </button>
      <button type="button" data-switch="second" aria-pressed={second} onClick={() => setSecond((was) => !was)}>
        The second surface
      </button>
      <Holder name="first" open={first} part={part} />
      <Holder name="second" open={second} part={part} />
    </main>
  )
}
