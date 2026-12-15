/**
 * The two top bars and a computer whose answer could not be read.
 *
 * The computer answered, so it is there: neither bar says the lost line for it. Each says the title of
 * the line that the lists say: the desktop bar in the form it has for a computer that is there, the
 * phone bar as plain words with no dot. The phone's spoken region says that title once where it says
 * Offline for a loss.
 */

import { act, cleanup, render, waitFor } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, describe, expect, it } from 'vitest'

import { App } from '../src/App'
import { AppProvider } from '../src/app/state'
import { fakeHost, type FakeHostControls } from '../src/host/fake'
import type { HostPort, VersionFit } from '../src/host/port'
import { MobileApp } from '../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
})

/** The host's own words for a loss, which the lost line shows and the line of an unread answer must not. */
const LOST_WORDS = 'this host cannot be contacted right now'

interface Shell {
  readonly open: (port: HostPort) => ReactNode
  /** The bar's line, where the words of the connection stand. */
  readonly line: string
  /** The bar's spoken region, where there is one that is told a change once. */
  readonly spoken: string | null
  /** Whether the bar draws the dot of a host in contact before the title: the desktop does, the phone does not. */
  readonly dot: boolean
}

const SHELLS: Readonly<Record<'desktop' | 'phone', Shell>> = {
  desktop: {
    open: (port) => (
      <AppProvider port={port}>
        <App />
      </AppProvider>
    ),
    line: '.topbar .connection',
    spoken: null,
    dot: true
  },
  phone: {
    open: (port) => (
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    ),
    line: '.m-connection',
    spoken: '.m-topbar [aria-live="polite"]',
    dot: false
  }
}

const FORMS: readonly { readonly name: string; readonly fit: VersionFit | undefined; readonly title: string }[] = [
  { name: 'older', fit: 'older', title: 'studio needs a KalaReach update.' },
  { name: 'newer', fit: 'newer', title: 'studio has a newer KalaReach than this app.' },
  { name: 'no fit', fit: undefined, title: "Could not read studio's answer." }
]

/** The computer `studio` in use. */
function inUse(): { readonly port: HostPort; readonly controls: FakeHostControls } {
  const { port, controls } = fakeHost()
  controls.setHostInUse({ kind: 'paired', reference: 'studio-reference', name: 'studio' })
  return { port, controls }
}

for (const [shellName, shell] of Object.entries(SHELLS)) {
  describe(`the ${shellName}'s top bar and a computer whose answer could not be read`, () => {
    for (const form of FORMS) {
      it(`says the title of its line, with the dot of a computer that is there only on the desktop: ${form.name}`, async () => {
        const { port, controls } = inUse()
        controls.setOpenUnread(form.fit === undefined ? {} : { versionFit: form.fit })
        render(shell.open(port))
        await waitFor(() => {
          expect(document.querySelector(shell.line)?.textContent).toBe(form.title)
        })
        // The lost line is not drawn; the dot is never the lost one, and the phone draws no dot at all.
        expect(document.querySelector(shell.line)?.textContent).not.toContain(LOST_WORDS)
        expect(document.querySelector(`${shell.line} .status-dot.offline`)).toBeNull()
        expect(document.querySelector(`${shell.line} .status-dot`) !== null).toBe(shell.dot)
      })
    }

    it('says the line of a loss again for a computer that is lost, which is not this', async () => {
      const { port, controls } = inUse()
      controls.setOpenUnread({ versionFit: 'older' })
      render(shell.open(port))
      await waitFor(() => {
        expect(document.querySelector(shell.line)?.textContent).toBe('studio needs a KalaReach update.')
      })
      act(() => {
        controls.setOpenUnread(null)
        controls.setConnected(false)
      })
      expect(document.querySelector(shell.line)?.textContent).toBe(LOST_WORDS)
      expect(document.querySelector(`${shell.line} .status-dot.offline`)).not.toBeNull()
    })
  })
}

describe("the phone's spoken region and a computer whose answer could not be read", () => {
  const spoken = (): string | undefined =>
    document.querySelector(SHELLS.phone.spoken ?? '')?.textContent ?? undefined

  for (const form of FORMS) {
    it(`says the title once, in place of Offline: ${form.name}`, async () => {
      const { port, controls } = inUse()
      controls.setOpenUnread(form.fit === undefined ? {} : { versionFit: form.fit })
      render(SHELLS.phone.open(port))
      await waitFor(() => {
        expect(spoken()).toBe(form.title)
      })
      expect(spoken()).not.toContain('Offline')
    })
  }

  it('still says Offline for a loss', async () => {
    const { port, controls } = inUse()
    controls.setConnected(false)
    render(SHELLS.phone.open(port))
    await waitFor(() => {
      expect(spoken()).toBe('Offline')
    })
  })

  it('changes at a loss to an unread answer and at an unread answer to a loss', async () => {
    const { port, controls } = inUse()
    controls.setConnected(false)
    render(SHELLS.phone.open(port))
    await waitFor(() => {
      expect(spoken()).toBe('Offline')
    })
    act(() => {
      controls.setOpenUnread({ versionFit: 'older' })
    })
    await waitFor(() => {
      expect(spoken()).toBe('studio needs a KalaReach update.')
    })
    act(() => {
      controls.setOpenUnread(null)
      controls.setConnected(false)
    })
    await waitFor(() => {
      expect(spoken()).toBe('Offline')
    })
  })
})

// The title is spoken by one speaker. On the Sessions place the line of the computer in use and the
// bar both say it for an open that could not be read, so the line says nothing aloud there.
describe('the Sessions place and the one speaker of the title of an unread answer', () => {
  const TITLE = 'studio needs a KalaReach update.'

  /** The whole shell, on the Sessions place. */
  function openSessions(port: HostPort): void {
    window.history.replaceState(null, '', '/?tab=sessions')
    try {
      render(SHELLS.phone.open(port))
    } finally {
      window.history.replaceState(null, '', '/')
    }
  }

  /** The spoken regions of the page that hold `words`. */
  const speakingOf = (words: string): Element[] =>
    Array.from(document.querySelectorAll('[aria-live="polite"]')).filter((region) =>
      (region.textContent ?? '').includes(words)
    )

  it('puts the title into exactly one spoken region for an open that could not be read', async () => {
    const { port, controls } = inUse()
    controls.setOpenUnread({ versionFit: 'older' })
    openSessions(port)
    await waitFor(() => {
      expect(document.querySelector('[data-testid="version-fit-line"]')).toHaveTextContent(TITLE)
      expect(document.querySelector('.m-topbar [aria-live="polite"]')?.textContent).toBe(TITLE)
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(speakingOf(TITLE)).toHaveLength(1)
  })

  it('lets the line speak and leaves the bar silent for an unread answer on a held connection', async () => {
    const { port, controls } = inUse()
    controls.setUnreadContact('older')
    openSessions(port)
    await waitFor(() => {
      expect(document.querySelector('[data-testid="version-fit-line"]')).toHaveTextContent(TITLE)
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(document.querySelector('.m-topbar [aria-live="polite"]')?.textContent).toBe('')
    expect(speakingOf(TITLE)).toHaveLength(1)
  })
})
