/**
 * The sheet that holds all the words of one entry of the phone's conversation.
 *
 * The sheet holds a copy of the entry's words. The copy ends when the entry is no longer in the stream and
 * when the opening it was taken under ends, changes, or stops letting the person read. The events at which
 * the stores drop a session's words are these: the host ends the opening (the share is revoked, the
 * opening closes), the session is opened again under another share, the screen changes to another session,
 * and the window forgets the session. Each is a case. A copy also goes when its sheet has gone after a
 * close, so that no later sheet can show it.
 */

import { useEffect, type ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import { MobileSession } from '../../src/mobile/views/MobileSession'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const OTHER_SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000102'
const FIRST = 'The first words that the sheet holds.'
const SECOND = 'The second words that the sheet holds.'

type Store = ReturnType<typeof useApp>['sessions']

/** Hands the window's store of sessions to the case, which drops what a session holds as the window does. */
function Peek({ onStore }: { readonly onStore: (store: Store) => void }): ReactNode {
  const { sessions } = useApp()
  useEffect(() => {
    onStore(sessions)
  }, [sessions, onStore])
  return null
}

function Screen({
  sessionId,
  grantId,
  onStore
}: {
  readonly sessionId: string
  readonly grantId: string | null
  readonly onStore: (store: Store) => void
}): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <>
      <MobileSession
        sessionId={sessionId}
        grantId={grantId}
        surface="ios"
        lifecycle={lifecycle}
        connected={true}
        onBack={() => undefined}
      />
      <Peek onStore={onStore} />
    </>
  )
}

/** Makes every row that is cut at twelve lines read as cut, as a long message is: jsdom measures no layout. */
function cutRows(): () => void {
  const inner = vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockImplementation(function (this: HTMLElement) {
    return this.parentElement?.classList.contains('m-clip') === true ? 1000 : 0
  })
  const room = vi.spyOn(Element.prototype, 'clientHeight', 'get').mockImplementation(function (this: Element) {
    return this.classList.contains('m-clip') ? 100 : 0
  })
  return () => {
    inner.mockRestore()
    room.mockRestore()
  }
}

/** What the open sheet holds, or the empty string where there is none. */
function sheetWords(): string {
  return screen.queryByTestId('stream-sheet')?.textContent ?? ''
}

async function openSheetOf(words: string): Promise<void> {
  const row = (await screen.findByText(words)).closest<HTMLElement>('.m-node')
  expect(row, `the row that says "${words}"`).not.toBeNull()
  if (row === null) return
  await userEvent.click(within(row).getByRole('button', { name: 'Show more of the agent’s message' }))
  await userEvent.click(within(row).getByRole('button', { name: 'Show all' }))
  await waitFor(() => {
    expect(sheetWords()).toContain(words)
  })
}

describe("the phone's sheet that holds all the words of an entry", () => {
  let restore: () => void = () => undefined

  beforeEach(() => {
    restore = cutRows()
  })

  afterEach(() => {
    restore()
  })

  /** A window with a conversation of two messages, and the sheet of the first one open. */
  async function withSheetOpen() {
    const { port, controls } = fakeHost()
    controls.records.appendEntry(SESSION, 'message', FIRST)
    controls.records.appendEntry(SESSION, 'message', SECOND)
    const stores: Store[] = []
    const onStore = (store: Store) => {
      stores.push(store)
    }
    const view = render(
      <AppProvider port={port}>
        <Screen sessionId={SESSION} grantId={null} onStore={onStore} />
      </AppProvider>
    )
    const again = (sessionId: string, grantId: string | null) => {
      view.rerender(
        <AppProvider port={port}>
          <Screen sessionId={sessionId} grantId={grantId} onStore={onStore} />
        </AppProvider>
      )
    }
    await openSheetOf(FIRST)
    return { controls, stores, again }
  }

  it('takes its words out of the document when the host ends the opening under it', async () => {
    const { controls } = await withSheetOpen()
    act(() => {
      controls.standings.say(SESSION, { state: 'ended', reason: 'revoked' })
    })
    await waitFor(() => {
      expect(sheetWords()).toBe('')
    })
    // The sheet itself goes too.
    await waitFor(() => {
      expect(screen.queryByTestId('stream-sheet')).toBeNull()
    }, { timeout: 4000 })
  })

  it('takes its words out of the document when the session is opened again under another share', async () => {
    const { again } = await withSheetOpen()
    act(() => {
      again(SESSION, 'another-share')
    })
    await waitFor(() => {
      expect(sheetWords()).toBe('')
    })
  })

  it('takes its words out of the document when the screen changes to another session', async () => {
    const { again } = await withSheetOpen()
    act(() => {
      again(OTHER_SESSION, null)
    })
    await waitFor(() => {
      expect(sheetWords()).toBe('')
    })
  })

  it('takes its words out of the document when the window forgets the session', async () => {
    const { stores } = await withSheetOpen()
    const store = stores.at(-1)
    expect(store, 'the window’s store of sessions').toBeDefined()
    act(() => {
      store?.forget(SESSION)
    })
    await waitFor(() => {
      expect(sheetWords()).toBe('')
    })
  })

  it('draws a link in the sheet inside a message of the page, as a link in a row is, and a press opens it', async () => {
    const { port, controls } = fakeHost()
    controls.records.appendEntry(SESSION, 'message', '[a short link](https://c.test/short)')
    render(
      <AppProvider port={port}>
        <Screen sessionId={SESSION} grantId={null} onStore={() => undefined} />
      </AppProvider>
    )
    await openSheetOf('a short link')
    const sheet = screen.getByTestId('stream-sheet')
    const link = within(sheet).getByRole('button', { name: 'a short link' })
    // The stylesheet sizes `.m-node .md-link` and the pane measures and presses the links of its messages.
    expect(link.closest('.m-node'), 'the message that the link is in').toBe(sheet)
    await userEvent.click(link)
    expect(controls.openedLinks).toEqual(['https://c.test/short'])
  })

  it('never shows the first words in a second sheet that another row opens after a close', async () => {
    await withSheetOpen()
    await userEvent.click(screen.getByRole('button', { name: 'Close this message' }))
    await waitFor(() => {
      expect(screen.queryByTestId('stream-sheet')).toBeNull()
    }, { timeout: 4000 })

    await openSheetOf(SECOND)
    expect(sheetWords()).toContain(SECOND)
    expect(sheetWords()).not.toContain(FIRST)
  })
})
