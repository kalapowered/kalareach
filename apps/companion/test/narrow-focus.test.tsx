/**
 * The focus when the window narrows, whichever of the drawing and the telling comes first.
 *
 * An engine decides by itself whether it draws a window's new form before it tells the page of the
 * change or after, and the page may be drawn again for a reason of its own between the engine's
 * answer and the telling. A control of the sidebar that had the focus as the window narrowed hands it
 * to "Menu" in every one of those orders. The test holds the answer and the telling apart: `resize`
 * changes what the narrow query answers and tells nobody, `tell` sends the change to those that listen.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, render, screen } from '@testing-library/react'

import { App } from '../src/App'
import { AppProvider } from '../src/app/state'
import { fakeHost } from '../src/host/fake'

/** The query that decides the narrow form, as the application writes it. */
const NARROW_QUERY = '(max-width: 720px)'

interface NarrowQuery {
  resize(narrow: boolean): void
  tell(): void
}

function controlNarrowQuery(): NarrowQuery {
  let narrow = false
  const listeners = new Set<EventListener>()
  vi.stubGlobal('matchMedia', (query: string) => ({
    get matches() {
      return query === NARROW_QUERY && narrow
    },
    media: query,
    onchange: null,
    addEventListener: (type: string, listener: EventListener) => {
      if (query === NARROW_QUERY && type === 'change') listeners.add(listener)
    },
    removeEventListener: (type: string, listener: EventListener) => {
      if (query === NARROW_QUERY && type === 'change') listeners.delete(listener)
    },
    addListener: () => undefined,
    removeListener: () => undefined,
    dispatchEvent: () => false
  }))
  return {
    resize: (value) => {
      narrow = value
    },
    tell: () => {
      act(() => {
        for (const listener of [...listeners]) listener(new Event('change'))
      })
    }
  }
}

/** Draws the application with the narrow query in the test's hand, and gives a way to draw it again. */
async function start(): Promise<{ drawAgain: () => void; query: NarrowQuery }> {
  const query = controlNarrowQuery()
  const { port } = fakeHost()
  // A new element each time, for an element that is the same as the last one draws nothing again.
  const tree = () => (
    <AppProvider port={port}>
      <App />
    </AppProvider>
  )
  const view = render(tree())
  // What the application asks of the host as it starts is answered before the case begins.
  await act(async () => {
    await new Promise<void>((resolve) => {
      setTimeout(resolve, 0)
    })
  })
  return {
    drawAgain: () => {
      view.rerender(tree())
    },
    query
  }
}

const menu = (): HTMLElement | null => screen.queryByRole('button', { name: 'Menu' })
const shownItem = (): HTMLElement => screen.getByRole('button', { name: /^Attention/, current: 'page' })
const accountItem = (): HTMLElement => screen.getByRole('button', { name: /^Account/ })

function expectMenuHasTheFocus(): void {
  const found = menu()
  expect(found, 'the page has its narrow form').not.toBeNull()
  expect(found).toHaveFocus()
  expect(found, 'the drawer did not open').toHaveAttribute('aria-expanded', 'false')
}

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('the focus when the window narrows, whichever of the drawing and the telling comes first', () => {
  for (const [what, controlOf] of [
    ['the item of the destination that is shown', shownItem],
    ['the Account item', accountItem]
  ] as const) {
    describe(`${what} had the focus`, () => {
      it('is told as the window changes, and the page is drawn narrow after: "Menu" has the focus', async () => {
        const { query } = await start()
        const control = controlOf()
        act(() => {
          control.focus()
        })
        expect(control).toHaveFocus()
        query.resize(true)
        query.tell()
        expectMenuHasTheFocus()
      })

      it('is drawn narrow by the engine, which took the focus off the control, before the page is told: "Menu" has the focus', async () => {
        const { query } = await start()
        const control = controlOf()
        act(() => {
          control.focus()
        })
        query.resize(true)
        act(() => {
          control.blur()
        })
        expect(menu(), 'the page has not been told: there is no "Menu"').toBeNull()
        query.tell()
        expectMenuHasTheFocus()
      })

      it('is drawn again before the page is told, with the focus on the control: "Menu" has the focus once it is told', async () => {
        const { query, drawAgain } = await start()
        const control = controlOf()
        act(() => {
          control.focus()
        })
        query.resize(true)
        drawAgain()
        expect(menu(), 'the page drew its narrow form before it was told').not.toBeNull()
        query.tell()
        expectMenuHasTheFocus()
      })

      it('is drawn again before the page is told, and the engine took the focus off the control after: "Menu" has the focus once it is told', async () => {
        const { query, drawAgain } = await start()
        const control = controlOf()
        act(() => {
          control.focus()
        })
        query.resize(true)
        drawAgain()
        act(() => {
          control.blur()
        })
        query.tell()
        expectMenuHasTheFocus()
      })
    })
  }

  it('is drawn again before the page is told, and the person put the focus on the page: the focus stays there', async () => {
    const { query, drawAgain } = await start()
    const control = accountItem()
    act(() => {
      control.focus()
    })
    query.resize(true)
    drawAgain()
    const main = screen.getByRole('main')
    act(() => {
      main.focus()
    })
    query.tell()
    expect(menu(), 'the page is told and has its narrow form').not.toBeNull()
    expect(main).toHaveFocus()
  })

  it('is told of the form it has again: the telling moves no focus and takes none from where the person put it', async () => {
    const { query } = await start()
    const account = accountItem()
    const shown = shownItem()
    act(() => {
      account.focus()
    })
    query.resize(true)
    query.tell()
    expectMenuHasTheFocus()

    // A control of the sidebar that has the focus now has it by the person's own act, as with the
    // drawer open, and the page that is told of the same form leaves it there.
    act(() => {
      shown.focus()
    })
    query.tell()
    expect(shown).toHaveFocus()

    const main = screen.getByRole('main')
    act(() => {
      main.focus()
    })
    query.tell()
    expect(main).toHaveFocus()
  })
})
