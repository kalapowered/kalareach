/**
 * The focus when the window changes form, whichever of the drawing and the telling comes first.
 *
 * An engine decides by itself whether it draws a window's new form before it tells the page of the
 * change or after, and the page may be drawn again for a reason of its own between the engine's
 * answer and the telling. A control of the sidebar that had the focus as the window narrowed hands it
 * to "Menu" in every one of those orders, unless the person has put the focus on another control since;
 * "Menu" or "Close menu", which has it as the window widens, hands it to the item of the destination
 * that is shown, whether the page is drawn wide before it is told or after. The test holds the answer
 * and the telling apart: `resize` changes what the narrow query answers and tells nobody, `tell`
 * sends the change to those that listen.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, render, screen } from '@testing-library/react'
import { StrictMode } from 'react'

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

/**
 * Draws the application with the narrow query in the test's hand, and gives a way to draw it again.
 * Under `strict` it is drawn inside `StrictMode`, which runs the clean-up of each control as it
 * mounts, as a development build does.
 */
async function start(strict = false): Promise<{ drawAgain: () => void; query: NarrowQuery }> {
  const query = controlNarrowQuery()
  const { port } = fakeHost()
  // A new element each time, for an element that is the same as the last one draws nothing again.
  const tree = () => {
    const app = (
      <AppProvider port={port}>
        <App />
      </AppProvider>
    )
    return strict ? <StrictMode>{app}</StrictMode> : app
  }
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

      it('is drawn narrow by the engine, which took the focus off the control, and the person put the focus on the page before the page is drawn again: the focus stays there', async () => {
        const { query, drawAgain } = await start()
        const control = controlOf()
        act(() => {
          control.focus()
        })
        query.resize(true)
        act(() => {
          control.blur()
        })
        const main = screen.getByRole('main')
        act(() => {
          main.focus()
        })
        drawAgain()
        expect(menu(), 'the page drew its narrow form before it was told').not.toBeNull()
        expect(main, 'the focus stays where the person put it as the page is drawn').toHaveFocus()
        query.tell()
        expect(main, 'the focus stays where the person put it once the page is told').toHaveFocus()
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

const menuButton = (): HTMLElement => screen.getByRole('button', { name: 'Menu' })
const closeButton = (): HTMLElement => screen.getByRole('button', { name: 'Close menu' })

/** The page in its narrow form, with the drawer open if `opensDrawer`, and the control that `controlOf` finds holding the focus. */
async function startNarrowWithFocus(
  opensDrawer: boolean,
  controlOf: () => HTMLElement
): Promise<{ drawAgain: () => void; query: NarrowQuery }> {
  const { drawAgain, query } = await start()
  query.resize(true)
  query.tell()
  if (opensDrawer) {
    act(() => {
      menuButton().click()
    })
  }
  const control = controlOf()
  act(() => {
    control.focus()
  })
  expect(control).toHaveFocus()
  return { drawAgain, query }
}

describe('the focus when the window widens, whichever of the drawing and the telling comes first', () => {
  for (const [what, opensDrawer, controlOf] of [
    ['"Menu"', false, menuButton],
    ['"Close menu"', true, closeButton]
  ] as const) {
    describe(`${what} had the focus`, () => {
      it('is told as the window changes, and the page is drawn wide after: the item of the destination that is shown has the focus', async () => {
        const { query } = await startNarrowWithFocus(opensDrawer, controlOf)
        query.resize(false)
        query.tell()
        expect(menu(), 'the page has its wide form').toBeNull()
        expect(shownItem()).toHaveFocus()
      })

      it('is drawn wide by the page before it is told, which removed the control that had the focus: the item of the destination that is shown has the focus', async () => {
        const { query, drawAgain } = await startNarrowWithFocus(opensDrawer, controlOf)
        query.resize(false)
        drawAgain()
        expect(menu(), 'the page drew its wide form before it was told').toBeNull()
        expect(shownItem(), 'the focus is on the item as the page is drawn').toHaveFocus()
        query.tell()
        expect(shownItem(), 'the focus stays on the item once the page is told').toHaveFocus()
      })
    })
  }

  // A development build runs the clean-up of "Menu" as it mounts, and as the window narrows the focus
  // is on "Menu" by then. The clean-up speaks only when the window is wide; if it spoke now, the
  // person who moved the focus off "Menu" and then widened the window would have it taken to the item.
  it('is drawn under StrictMode, where the clean-up of "Menu" runs as it mounts with the focus on it: the focus the person took off it stays off as the window widens', async () => {
    const { query } = await start(true)
    act(() => {
      accountItem().focus()
    })
    query.resize(true)
    query.tell()
    expectMenuHasTheFocus()

    act(() => {
      menuButton().blur()
    })
    expect(document.body, 'the focus is on no control').toHaveFocus()
    query.resize(false)
    query.tell()
    expect(menu(), 'the page has its wide form').toBeNull()
    expect(document.body, 'the focus stays on no control').toHaveFocus()
  })
})
