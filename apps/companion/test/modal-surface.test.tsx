/**
 * What `useModalSurface` does to the page behind a surface, with more than one surface open and
 * with a page that already holds some parts inert.
 *
 * A web view without layout cannot say how far a part scrolls, so each scroller here is given its
 * sizes. `jsdom` has no `inert`, so a property that reflects the attribute stands in for it before
 * the hook's module reads the feature test.
 */

import { act, cleanup, render } from '@testing-library/react'
import { useRef, type ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

/**
 * What the stand-in has been asked to write. It sets the attribute as the engines do: setting
 * `inert` to true writes the attribute again when it is already there, and that tells every
 * observer of the part, as it does in the real engines. A writer that never stops is cut off at
 * `limit`, so that a hold that writes without end fails its case and does not stop the run.
 */
const inertWrites = vi.hoisted(() => {
  const state = { count: 0, limit: 200 }
  Object.defineProperty(HTMLElement.prototype, 'inert', {
    configurable: true,
    get(this: HTMLElement) {
      return this.hasAttribute('inert')
    },
    set(this: HTMLElement, value: boolean) {
      state.count += 1
      if (state.count > state.limit) return
      if (value) this.setAttribute('inert', '')
      else this.removeAttribute('inert')
    }
  })
  return state
})

import { useModalSurface, type ModalSurfaceOptions } from '../src/components/ui'

afterEach(() => {
  cleanup()
  inertWrites.count = 0
})

/** Gives an element the sizes a layout would, since there is none. */
function sized(element: HTMLElement, scroll: { top: number; height: number; shows: number }): void {
  element.style.overflowY = 'auto'
  Object.defineProperty(element, 'scrollHeight', { configurable: true, value: scroll.height })
  Object.defineProperty(element, 'clientHeight', { configurable: true, value: scroll.shows })
  Object.defineProperty(element, 'scrollTop', { configurable: true, writable: true, value: scroll.top })
}

function wheel(target: Element, deltaY: number): boolean {
  const event = new WheelEvent('wheel', { deltaY, bubbles: true, cancelable: true })
  target.dispatchEvent(event)
  return event.defaultPrevented
}

/** Presses a key at a part, and says whether the key was cancelled, which is what holds a page still. */
function press(target: Element, key: string, init: KeyboardEventInit = {}): boolean {
  const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init })
  target.dispatchEvent(event)
  return event.defaultPrevented
}

const TOWARDS_THE_END = ['PageDown', 'End', 'ArrowDown', ' '] as const
const TOWARDS_THE_START = ['PageUp', 'Home', 'ArrowUp'] as const

function Surface({
  id,
  open,
  options,
  children
}: {
  readonly id: string
  readonly open: boolean
  readonly options?: ModalSurfaceOptions
  readonly children?: ReactNode
}): ReactNode {
  const ref = useRef<HTMLDivElement | null>(null)
  useModalSurface(ref, open, () => undefined, options)
  return open ? (
    <div ref={ref} data-testid={id} role="dialog" aria-label={id}>
      <button type="button">{id}</button>
      {children}
    </div>
  ) : null
}

/** A sidebar that the page makes inert by its own rule (`narrow`), and one surface that holds it while `open`. */
function sidebarPage(): {
  Page: (props: { readonly narrow: boolean; readonly open: boolean }) => ReactNode
  held: () => boolean | undefined
  sidebar: () => HTMLElement | null
} {
  const sidebar = { current: null as HTMLElement | null }
  function Page({ narrow, open }: { readonly narrow: boolean; readonly open: boolean }): ReactNode {
    return (
      <>
        <aside
          ref={(element) => {
            sidebar.current = element
          }}
          inert={narrow}
        />
        <Surface id="sheet" open={open} options={{ inactive: [sidebar] }} />
      </>
    )
  }
  return { Page, held: () => sidebar.current?.hasAttribute('inert'), sidebar: () => sidebar.current }
}

describe('the parts of the page a surface holds', () => {
  it('goes back to the value each had, so that a part held for another reason stays held', () => {
    const closedDrawer = { current: null as HTMLElement | null }
    const workspace = { current: null as HTMLElement | null }
    function Page({ open }: { readonly open: boolean }): ReactNode {
      return (
        <>
          <aside
            ref={(element) => {
              closedDrawer.current = element
            }}
            inert
          />
          <div
            ref={(element) => {
              workspace.current = element
            }}
          />
          <Surface id="sheet" open={open} options={{ inactive: [closedDrawer, workspace] }} />
        </>
      )
    }
    const { rerender } = render(<Page open={false} />)
    expect(closedDrawer.current?.hasAttribute('inert')).toBe(true)
    expect(workspace.current?.hasAttribute('inert')).toBe(false)

    rerender(<Page open />)
    expect(closedDrawer.current?.hasAttribute('inert')).toBe(true)
    expect(workspace.current?.hasAttribute('inert')).toBe(true)

    rerender(<Page open={false} />)
    expect(workspace.current?.hasAttribute('inert')).toBe(false)
    // The drawer is closed, which is why it is inert, and the surface that held it for a while gives
    // it back as it found it.
    expect(closedDrawer.current?.hasAttribute('inert')).toBe(true)
  })

  it('keeps a part held while the page changes it, and gives it back as the page last made it', async () => {
    const sidebar = { current: null as HTMLElement | null }
    function Page({ narrow, open }: { readonly narrow: boolean; readonly open: boolean }): ReactNode {
      return (
        <>
          <aside
            ref={(element) => {
              sidebar.current = element
            }}
            inert={narrow}
          />
          <Surface id="sheet" open={open} options={{ inactive: [sidebar] }} />
        </>
      )
    }
    const held = (): boolean | undefined => sidebar.current?.hasAttribute('inert')

    // The window is narrow as the surface opens, and wide as it goes: the sidebar is held, then reachable.
    const { rerender } = render(<Page narrow open={false} />)
    rerender(<Page narrow open />)
    await act(async () => {
      rerender(<Page narrow={false} open />)
    })
    expect(held(), 'the page made it reachable, and the surface still holds it').toBe(true)
    rerender(<Page narrow={false} open={false} />)
    expect(held(), 'it is as the page made it').toBe(false)

    // The window is wide as the surface opens, and narrow as it goes: the closed sidebar is inert.
    rerender(<Page narrow={false} open />)
    await act(async () => {
      rerender(<Page narrow open />)
    })
    expect(held()).toBe(true)
    rerender(<Page narrow open={false} />)
    expect(held(), 'it is as the page made it').toBe(true)
  })

  it('gives a part back as the page made it when the page changes it in the same render that closes the surface', () => {
    const { Page, held } = sidebarPage()
    const { rerender } = render(<Page narrow open={false} />)
    rerender(<Page narrow open />)
    expect(held()).toBe(true)
    // One render makes the sidebar reachable and ends the hold, so the hold has not been told of the
    // page's change when it ends: it reads that change as it lets go.
    rerender(<Page narrow={false} open={false} />)
    expect(held(), 'it is as the page made it').toBe(false)
  })

  it('writes a part only when its value changes', async () => {
    // A closed sidebar is inert already: the hold does not write it, nor does the page's own write of
    // the value it has (which tells the hold again) bring a write, nor does the release.
    const closed = sidebarPage()
    const { rerender, unmount } = render(<closed.Page narrow open={false} />)
    inertWrites.count = 0
    rerender(<closed.Page narrow open />)
    expect(inertWrites.count, 'a part that is inert is not written as the hold begins').toBe(0)
    await act(async () => {
      closed.sidebar()?.setAttribute('inert', '')
    })
    expect(inertWrites.count, 'a write of the value the part has is not answered by a write').toBe(0)
    rerender(<closed.Page narrow open={false} />)
    expect(inertWrites.count, 'a part that is inert as the page made it is not written as the hold ends').toBe(0)
    expect(closed.held()).toBe(true)
    unmount()

    // A reachable part is written twice: inert as the hold begins, and as it was as the hold ends.
    const reachable = sidebarPage()
    const second = render(<reachable.Page narrow={false} open={false} />)
    inertWrites.count = 0
    second.rerender(<reachable.Page narrow={false} open />)
    expect(inertWrites.count, 'a reachable part is written once as the hold begins').toBe(1)
    second.rerender(<reachable.Page narrow={false} open={false} />)
    expect(inertWrites.count, 'and once as the hold ends').toBe(2)
    expect(reachable.held()).toBe(false)
  })

  it('leaves a part to the page once the surface has gone', async () => {
    const { Page, held } = sidebarPage()
    const { rerender } = render(<Page narrow open={false} />)
    rerender(<Page narrow open />)
    rerender(<Page narrow open={false} />)
    expect(held(), 'the closed sidebar is inert as it was found').toBe(true)
    await act(async () => {
      rerender(<Page narrow={false} open={false} />)
    })
    expect(held(), 'the page made it reachable after the surface had gone').toBe(false)
  })

  it('is all of the page outside the surface’s branch, but the surface’s own layer and the page’s announcements', () => {
    function Page({ open }: { readonly open: boolean }): ReactNode {
      return (
        <div id="root-like">
          <div data-testid="shell">
            <header data-testid="bar" />
            <div data-testid="layer">
              <div data-testid="scrim" />
              <Surface id="sheet" open={open} options={{ inactive: 'page', still: open }} />
            </div>
            <footer data-testid="foot" />
          </div>
          <div data-testid="region" data-announcements="" aria-live="polite" />
          <div data-testid="elsewhere" />
        </div>
      )
    }
    const { getByTestId, rerender } = render(<Page open />)
    const inert = (id: string): boolean => getByTestId(id).hasAttribute('inert')
    expect(inert('bar')).toBe(true)
    expect(inert('foot')).toBe(true)
    expect(inert('elsewhere')).toBe(true)
    expect(inert('scrim'), 'a press on the surface’s own scrim has to reach it').toBe(false)
    expect(inert('layer')).toBe(false)
    expect(inert('shell')).toBe(false)
    expect(inert('region'), 'what is said to the page is still said').toBe(false)

    rerender(<Page open={false} />)
    for (const id of ['bar', 'foot', 'elsewhere', 'region']) expect(inert(id)).toBe(false)
  })
})

describe('a part that two surfaces hold at once', () => {
  /** A sidebar that the page makes inert by its own rule (`narrow`), and two surfaces that can hold it. */
  function twoSurfaces(): {
    Page: (props: { readonly narrow: boolean; readonly first: boolean; readonly second: boolean }) => ReactNode
    held: () => boolean | undefined
  } {
    const sidebar = { current: null as HTMLElement | null }
    function Page({
      narrow,
      first,
      second
    }: {
      readonly narrow: boolean
      readonly first: boolean
      readonly second: boolean
    }): ReactNode {
      return (
        <>
          <aside
            ref={(element) => {
              sidebar.current = element
            }}
            inert={narrow}
          />
          <Surface id="first" open={first} options={{ inactive: [sidebar] }} />
          <Surface id="second" open={second} options={{ inactive: [sidebar] }} />
        </>
      )
    }
    return { Page, held: () => sidebar.current?.hasAttribute('inert') }
  }

  /** Which of the two closes first; each case runs both. */
  const ORDERS = ['first', 'second'] as const

  it('holds it until the last of the two lets go, and then gives it back as the page made it, whichever closes first', async () => {
    for (const closesFirst of ORDERS) {
      const { Page, held } = twoSurfaces()
      const { rerender, unmount } = render(<Page narrow={false} first={false} second={false} />)
      inertWrites.count = 0
      const state = { narrow: false, first: false, second: false }
      const change = async (next: Partial<typeof state>): Promise<void> => {
        Object.assign(state, next)
        await act(async () => {
          rerender(<Page {...state} />)
        })
      }
      const then = (what: string): string => `${what}, when the one that opened ${closesFirst} closes first`

      await change({ first: true })
      await change({ second: true })
      expect(inertWrites.count, then('the two holds do not write the part again and again')).toBeLessThan(10)
      expect(held(), then('both hold it')).toBe(true)

      await change({ narrow: true })
      expect(held(), then('the page made it inert, and it stays so')).toBe(true)
      await change({ narrow: false })
      expect(held(), then('the page made it reachable, and both still hold it')).toBe(true)

      await change({ [closesFirst]: false })
      expect(held(), then('the other surface still holds it')).toBe(true)
      await change({ narrow: true })
      expect(held(), then('the page made it inert while the other surface holds it')).toBe(true)
      await change({ narrow: false })
      expect(held(), then('the page made it reachable while the other surface holds it')).toBe(true)
      await change({ first: false, second: false })
      expect(held(), then('it is as the page last made it')).toBe(false)

      // The page's last value is the one it goes back to: made inert while held, it stays inert.
      await change({ first: true, second: true })
      await change({ narrow: true })
      await change({ [closesFirst]: false })
      expect(held(), then('the other surface still holds it')).toBe(true)
      await change({ first: false, second: false })
      expect(held(), then('it is as the page last made it')).toBe(true)
      expect(inertWrites.count, then('the holds wrote the part a few times, not without end')).toBeLessThan(30)
      unmount()
    }
  })

  it('goes back to the closed sidebar it found, whichever of the two closes first', async () => {
    for (const closesFirst of ORDERS) {
      const { Page, held } = twoSurfaces()
      const { rerender, unmount } = render(<Page narrow first={false} second={false} />)
      inertWrites.count = 0
      await act(async () => {
        rerender(<Page narrow first second />)
      })
      expect(held(), `both hold it, when the one that opened ${closesFirst} closes first`).toBe(true)
      await act(async () => {
        rerender(<Page narrow first={closesFirst !== 'first'} second={closesFirst !== 'second'} />)
      })
      expect(held(), `the other surface still holds it, when the one that opened ${closesFirst} closes first`).toBe(true)
      await act(async () => {
        rerender(<Page narrow first={false} second={false} />)
      })
      expect(held(), `it is as it was found, when the one that opened ${closesFirst} closes first`).toBe(true)
      expect(inertWrites.count, 'the holds do not write the part again and again').toBeLessThan(10)
      unmount()
    }
  })
})

describe('a wheel while a surface is open', () => {
  it('moves what is inside the surface, as far as it goes, and nothing behind it', () => {
    function Page(): ReactNode {
      return (
        <Surface id="sheet" open options={{ still: true }}>
          <div data-testid="body">
            <p data-testid="words">words</p>
          </div>
          <header data-testid="header" />
        </Surface>
      )
    }
    const { getByTestId } = render(<Page />)
    const body = getByTestId('body')
    sized(body, { top: 0, height: 500, shows: 200 })
    expect(wheel(getByTestId('words'), 100), 'the body has room below').toBe(false)
    expect(wheel(getByTestId('words'), -100), 'the body is at its start').toBe(true)
    sized(body, { top: 300, height: 500, shows: 200 })
    expect(wheel(getByTestId('words'), 100), 'the body is at its end').toBe(true)
    expect(wheel(getByTestId('words'), -100), 'the body has room above').toBe(false)
    expect(wheel(getByTestId('header'), 100), 'a part with nothing to scroll').toBe(true)
    expect(wheel(document.body, 100), 'the page behind').toBe(true)
  })

  it('is held by the surface that is on top and by no other', () => {
    function Page({ upper }: { readonly upper: boolean }): ReactNode {
      return (
        <>
          <Surface id="lower" open options={{ still: true }}>
            <div data-testid="lower-body" />
          </Surface>
          <Surface id="upper" open={upper} options={{ still: true }}>
            <div data-testid="upper-body" />
          </Surface>
        </>
      )
    }
    const { getByTestId, rerender } = render(<Page upper={false} />)
    sized(getByTestId('lower-body'), { top: 0, height: 500, shows: 200 })
    expect(wheel(getByTestId('lower-body'), 100), 'the only surface scrolls its own body').toBe(false)

    rerender(<Page upper />)
    sized(getByTestId('upper-body'), { top: 0, height: 500, shows: 200 })
    expect(wheel(getByTestId('upper-body'), 100), 'the surface on top scrolls its own body').toBe(false)
    expect(wheel(getByTestId('lower-body'), 100), 'the surface under it holds nothing of its own').toBe(true)

    rerender(<Page upper={false} />)
    expect(wheel(getByTestId('lower-body'), 100), 'it holds again once the one over it has gone').toBe(false)
  })

  it('lets a wheel go once the surface has gone', () => {
    const { rerender, container } = render(<Surface id="sheet" open options={{ still: true }} />)
    expect(wheel(container, 100)).toBe(true)
    act(() => {
      rerender(<Surface id="sheet" open={false} options={{ still: true }} />)
    })
    expect(wheel(container, 100)).toBe(false)
  })
})

describe('a key that scrolls while a surface is open', () => {
  function Page(): ReactNode {
    return (
      <Surface id="sheet" open options={{ still: true }}>
        <div data-testid="list">
          <p tabIndex={-1} data-testid="in-list">
            one
          </p>
        </div>
        <input data-testid="field" type="text" />
        <textarea data-testid="area" />
        <select data-testid="select">
          <option>a</option>
        </select>
        <input data-testid="radio" type="radio" />
        <input data-testid="check" type="checkbox" />
        <div data-testid="edit" contentEditable="true" />
        <div role="slider" tabIndex={0} data-testid="slider" />
        <button type="button" data-testid="button">
          press
        </button>
        <details>
          <summary data-testid="summary">more</summary>
        </details>
        <a href="#there" data-testid="link">
          link
        </a>
        <h2 data-testid="title">title</h2>
      </Surface>
    )
  }
  const every = [...TOWARDS_THE_END, ...TOWARDS_THE_START]

  it('is the field’s own, the select’s, the choice’s and the slider’s, which read it themselves', () => {
    const { getByTestId } = render(<Page />)
    for (const id of ['field', 'area', 'select', 'radio', 'edit', 'slider']) {
      for (const key of every) expect(press(getByTestId(id), key), `${key} at ${id}`).toBe(false)
      expect(press(getByTestId(id), ' ', { shiftKey: true }), `Shift+Space at ${id}`).toBe(false)
    }
  })

  it('is a press where Space presses the part: a button, a checkbox, a summary', () => {
    const { getByTestId } = render(<Page />)
    for (const id of ['button', 'check', 'summary']) {
      expect(press(getByTestId(id), ' '), `Space at ${id}`).toBe(false)
      expect(press(getByTestId(id), ' ', { shiftKey: true }), `Shift+Space at ${id}`).toBe(false)
      // The same part does not read an arrow or a page key, so these would go to the page.
      for (const key of ['ArrowDown', 'PageDown', 'End', 'ArrowUp', 'PageUp', 'Home']) {
        expect(press(getByTestId(id), key), `${key} at ${id}`).toBe(true)
      }
    }
  })

  it('is cancelled where nothing in the surface reads it or can follow it, so it never reaches the page', () => {
    const { getByTestId } = render(<Page />)
    for (const id of ['title', 'link', 'in-list']) {
      for (const key of every) expect(press(getByTestId(id), key), `${key} at ${id}`).toBe(true)
      expect(press(getByTestId(id), ' ', { shiftKey: true }), `Shift+Space at ${id}`).toBe(true)
    }
    expect(press(document.body, 'PageDown'), 'with the focus on the page').toBe(true)
    // Keys that scroll nothing, and Space held with a command key, are no scroll.
    expect(press(getByTestId('title'), 'a')).toBe(false)
    expect(press(getByTestId('title'), 'Tab')).toBe(false)
    expect(press(getByTestId('title'), ' ', { ctrlKey: true })).toBe(false)
  })

  it('is the scroller’s, inside the surface, as far as it goes, and then nothing moves', () => {
    const { getByTestId } = render(<Page />)
    const list = getByTestId('list')
    const item = getByTestId('in-list')
    sized(list, { top: 0, height: 500, shows: 200 })
    for (const key of TOWARDS_THE_END) expect(press(item, key), `${key} with room below`).toBe(false)
    for (const key of TOWARDS_THE_START) expect(press(item, key), `${key} at the start`).toBe(true)
    expect(press(item, ' ', { shiftKey: true }), 'Shift+Space at the start').toBe(true)

    sized(list, { top: 300, height: 500, shows: 200 })
    for (const key of TOWARDS_THE_END) expect(press(item, key), `${key} at the end`).toBe(true)
    for (const key of TOWARDS_THE_START) expect(press(item, key), `${key} with room above`).toBe(false)
    expect(press(item, ' ', { shiftKey: true }), 'Shift+Space with room above').toBe(false)
  })

  it('is held by the surface that is on top and gone with it', () => {
    function Two({ upper }: { readonly upper: boolean }): ReactNode {
      return (
        <>
          <Surface id="lower" open options={{ still: true }}>
            <div data-testid="lower-list">
              <button type="button" data-testid="lower-item">
                one
              </button>
            </div>
          </Surface>
          <Surface id="upper" open={upper} options={{ still: true }}>
            <div data-testid="upper-list">
              <p tabIndex={-1} data-testid="upper-item">
                one
              </p>
            </div>
          </Surface>
        </>
      )
    }
    const { getByTestId, rerender } = render(<Two upper={false} />)
    sized(getByTestId('lower-list'), { top: 0, height: 500, shows: 200 })
    expect(press(getByTestId('lower-item'), 'PageDown'), 'the only surface lets its list scroll').toBe(false)
    rerender(<Two upper />)
    expect(press(getByTestId('lower-item'), 'PageDown'), 'the surface on top holds the page').toBe(true)
    sized(getByTestId('upper-list'), { top: 0, height: 500, shows: 200 })
    expect(press(getByTestId('upper-item'), 'PageDown'), 'the surface on top lets its own list scroll').toBe(false)
    rerender(<Two upper={false} />)
    expect(press(getByTestId('lower-item'), 'PageDown'), 'it holds again once the one over it has gone').toBe(false)
    act(() => {
      rerender(<Surface id="sheet" open={false} options={{ still: true }} />)
    })
    expect(press(document.body, 'PageDown'), 'nothing holds the page once the surface has gone').toBe(false)
  })
})

describe('where the focus goes as a surface is removed', () => {
  function Page({ open }: { readonly open: boolean }): ReactNode {
    return (
      <main data-testid="main" tabIndex={-1}>
        <button type="button" data-testid="opener">
          opener
        </button>
        <button type="button" data-testid="other">
          other
        </button>
        <Surface id="sheet" open={open}>
          <button type="button" data-testid="inside">
            inside
          </button>
        </Surface>
      </main>
    )
  }

  /** A page with the surface open, from a press on the opener. */
  function opened(): ReturnType<typeof render> {
    const view = render(<Page open={false} />)
    view.getByTestId('opener').focus()
    view.rerender(<Page open />)
    expect(document.activeElement, 'the surface takes the focus').not.toBe(view.getByTestId('opener'))
    return view
  }

  it('is the opener, when the focus is on the page’s body as the surface goes', () => {
    const view = opened()
    view.getByTestId('inside').focus()
    view.rerender(<Page open={false} />)
    expect(document.activeElement).toBe(view.getByTestId('opener'))
  })

  it('is the opener, when the focus rests on a part the surface sat in', () => {
    const view = opened()
    // As an engine that gives a pressed button no focus leaves it: on the nearest part that takes it.
    view.getByTestId('main').focus()
    expect(document.activeElement).toBe(view.getByTestId('main'))
    view.rerender(<Page open={false} />)
    expect(document.activeElement).toBe(view.getByTestId('opener'))
  })

  it('stays where the person put it, when it is on any other part of the page', () => {
    const view = opened()
    view.getByTestId('other').focus()
    view.rerender(<Page open={false} />)
    expect(document.activeElement).toBe(view.getByTestId('other'))
  })

  it('is each surface’s own opener, the one under a newer surface included', () => {
    function Stack({ lower, upper }: { readonly lower: boolean; readonly upper: boolean }): ReactNode {
      return (
        <main data-testid="stack">
          <button type="button" data-testid="page-opener">
            page
          </button>
          <Surface id="lower" open={lower}>
            <button type="button" data-testid="lower-opener">
              opens the upper
            </button>
          </Surface>
          <Surface id="upper" open={upper} />
        </main>
      )
    }
    const view = render(<Stack lower={false} upper={false} />)
    view.getByTestId('page-opener').focus()
    view.rerender(<Stack lower upper={false} />)
    view.getByTestId('lower-opener').focus()
    view.rerender(<Stack lower upper />)
    // The newer surface goes first: the focus is the one it was opened from, a part of the lower one.
    view.getByTestId('stack').focus()
    view.rerender(<Stack lower upper={false} />)
    expect(document.activeElement).toBe(view.getByTestId('lower-opener'))
    view.getByTestId('stack').focus()
    view.rerender(<Stack lower={false} upper={false} />)
    expect(document.activeElement).toBe(view.getByTestId('page-opener'))
  })
})

describe('where the focus goes as a surface is removed, when it was told where', () => {
  /** A page whose surface is told to return the focus to its opener, which can leave the page. */
  function Told({
    open,
    hasOpener,
    hasFallback
  }: {
    readonly open: boolean
    readonly hasOpener: boolean
    readonly hasFallback: boolean
  }): ReactNode {
    const opener = useRef<HTMLButtonElement | null>(null)
    const fallback = useRef<HTMLParagraphElement | null>(null)
    return (
      <main>
        {hasOpener ? (
          <button type="button" ref={opener} data-testid="opener">
            opener
          </button>
        ) : null}
        <p ref={fallback} tabIndex={-1} data-testid="fallback">
          state
        </p>
        <Surface
          id="sheet"
          open={open}
          options={{ returnTo: opener, whenGone: hasFallback ? () => fallback.current : undefined }}
        >
          <button type="button" data-testid="inside">
            inside
          </button>
        </Surface>
      </main>
    )
  }

  /** The surface open from a press on the opener, with the focus inside it. */
  function openedInside(hasFallback: boolean): ReturnType<typeof render> {
    const view = render(<Told open={false} hasOpener hasFallback={hasFallback} />)
    view.getByTestId('opener').focus()
    view.rerender(<Told open hasOpener hasFallback={hasFallback} />)
    view.getByTestId('inside').focus()
    return view
  }

  it('is the opener, while the opener is in the page', () => {
    const view = openedInside(true)
    view.rerender(<Told open={false} hasOpener hasFallback />)
    expect(document.activeElement).toBe(view.getByTestId('opener'))
  })

  it('is the fallback, when the opener has left the page by the time the surface goes', () => {
    const view = openedInside(true)
    view.rerender(<Told open={false} hasOpener={false} hasFallback />)
    expect(view.queryByTestId('opener')).toBeNull()
    expect(document.activeElement).toBe(view.getByTestId('fallback'))
  })

  for (const fallback of [false, true]) {
    for (const box of ['visible', 'above', 'keyboard', 'chat'] as const) {
      it(`returns focus to the ${fallback ? 'fallback' : 'opener'} without scrolling only for a visible terminal control (${box})`, () => {
        const frame = (open: boolean) => (
          <div className="m-main" data-testid="frame">
            <div className="m-session" data-pane={box === 'chat' ? 'semantic' : 'terminal'}>
              <div className="ms-composer-line">
                <Told open={open} hasOpener={open || !fallback} hasFallback />
              </div>
            </div>
          </div>
        )
        const view = render(frame(true))
        const area = view.getByTestId('frame')
        const target = view.getByTestId(fallback ? 'fallback' : 'opener')
        vi.spyOn(area, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 77, 320, 223))
        vi.spyOn(target, 'getBoundingClientRect').mockReturnValue(new DOMRect(16, box === 'above' ? 60 : 149, 288, 115))
        const focus = vi.spyOn(target, 'focus')
        vi.stubGlobal('visualViewport', { offsetTop: 0, height: box === 'keyboard' ? 240 : 300 })
        try {
          view.getByTestId('inside').focus()
          view.rerender(frame(false))
          expect(document.activeElement).toBe(target)
          expect(focus).toHaveBeenCalledWith(box === 'visible' ? { preventScroll: true } : undefined)
        } finally {
          vi.unstubAllGlobals()
        }
      })
    }
  }

  it('is as it is with no returnTo, when the opener has gone and the page names no fallback', () => {
    const view = openedInside(false)
    view.rerender(<Told open={false} hasOpener={false} hasFallback={false} />)
    // The control that had the focus as the surface came is gone with the opener: nothing takes it.
    expect(document.activeElement).toBe(document.body)
  })
})
