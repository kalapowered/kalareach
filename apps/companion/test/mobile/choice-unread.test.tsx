/**
 * What the phone says while no read has shown which computer is in use: one sentence where a read
 * ran and could not tell, no mark of a computer in use and no title that says none is, and a screen
 * that is drawn again when a read tells. The title that says none is in use is not drawn either where
 * a read names a computer in use, whatever the connection holds.
 *
 * The scripted host stands in for native code and gives the views native code would give. Each case
 * holds what is drawn, and what is not.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import { App } from '../../src/App'
import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostPort, HostRow, PairingView } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { MobileSessions } from './with-reader'

afterEach(() => {
  cleanup()
  window.history.pushState({}, '', '/')
})

const SAID = 'This phone could not read which computer is in use.'
const LIST_UNREAD = 'This phone could not read its list of computers.'

const STUDIO: HostRow = {
  reference: 'studio-reference',
  in_use: false,
  name: 'studio',
  mark: '3fa9-1c07-b2e4-77ab',
  owner: false,
  authority: 'view sessions',
  grant_expires_at_ms: null,
  in_contact: null
}

const LAPTOP: HostRow = { ...STUDIO, reference: 'laptop-reference', name: 'laptop', mark: '41b2-9c0d-77e1-02aa' }

/** A read that ran and could not tell which computer is in use. */
const NOT_TOLD: Partial<PairingView> = { hosts: [STUDIO, LAPTOP], in_use_known: false, in_use_settled: true }

/** The phone on its Computers place, with `change` as what native code last said of the pairing. */
async function onTheComputers(change: Partial<PairingView>): Promise<{ controls: FakeHostControls }> {
  const { port, controls } = fakeHost()
  render(
    <AppProvider port={port}>
      <MobileApp surface="ios" />
    </AppProvider>
  )
  act(() => {
    controls.setPairing(change)
  })
  await userEvent.click(await screen.findByRole('button', { name: 'Computers' }))
  return { controls }
}

function said(): HTMLElement[] {
  return screen.queryAllByTestId('choice-unread')
}

describe('the computers place of a phone while which computer is in use is not known', () => {
  it('says so once above the cards, marks no card as in use, and keeps the control on each', async () => {
    const { controls } = await onTheComputers(NOT_TOLD)
    const cards = await screen.findByTestId('computer-cards')
    const sentence = await screen.findByTestId('choice-unread')
    expect(sentence.textContent).toBe(SAID)
    expect(said(), 'the sentence stands once').toHaveLength(1)
    expect(
      sentence.compareDocumentPosition(cards) & Node.DOCUMENT_POSITION_FOLLOWING,
      'the sentence stands above the cards'
    ).toBeTruthy()
    expect(screen.queryByTestId('host-in-use'), 'no card is marked as in use').toBeNull()
    expect(document.querySelector('[data-in-use]'), 'no card carries the mark').toBeNull()
    expect(within(cards).queryByText('In use'), 'no card says it is in use').toBeNull()
    expect(screen.getAllByTestId('use-host'), 'each card keeps the control that uses it').toHaveLength(2)

    // The first read that tells takes the sentence away.
    act(() => {
      controls.setPairing({ in_use_known: true })
    })
    await waitFor(() => {
      expect(said()).toHaveLength(0)
    })
  })

  it('says nothing before a read of the choice has run, and says it once one ran and could not tell', async () => {
    const { controls } = await onTheComputers({ ...NOT_TOLD, in_use_settled: false })
    await screen.findByTestId('computer-cards')
    expect(said(), 'no read has run, so none could not tell').toHaveLength(0)
    expect(screen.queryByTestId('host-in-use')).toBeNull()

    act(() => {
      controls.setPairing({ in_use_settled: true })
    })
    expect(await screen.findByTestId('choice-unread')).toHaveTextContent(SAID)
  })

  it('says nothing where the choice is known to be none', async () => {
    await onTheComputers({ hosts: [STUDIO, LAPTOP], in_use_known: true, in_use_settled: true })
    await screen.findByTestId('computer-cards')
    expect(said()).toHaveLength(0)
  })
})

describe('the pairing screen of a phone while which computer is in use is not known', () => {
  it('says so once above the rows, marks no row as in use, and keeps the control on each', async () => {
    await onTheComputers(NOT_TOLD)
    await userEvent.click(await screen.findByTestId('pair-another'))
    const rows = await screen.findByTestId('paired-hosts')
    const sentence = await screen.findByTestId('choice-unread')
    expect(sentence.textContent).toBe(SAID)
    expect(said(), 'the sentence stands once').toHaveLength(1)
    expect(
      sentence.compareDocumentPosition(rows) & Node.DOCUMENT_POSITION_FOLLOWING,
      'the sentence stands above the rows'
    ).toBeTruthy()
    expect(within(rows).queryByTestId('host-in-use'), 'no row is marked as in use').toBeNull()
    expect(within(rows).getAllByTestId('use-host'), 'each row keeps the control that uses it').toHaveLength(2)
  })

  it('says nothing before a read of the choice has run, and says it once one ran and could not tell', async () => {
    const { controls } = await onTheComputers({ ...NOT_TOLD, in_use_settled: false })
    await userEvent.click(await screen.findByTestId('pair-another'))
    const rows = await screen.findByTestId('paired-hosts')
    expect(said(), 'no read has run, so none could not tell').toHaveLength(0)
    expect(within(rows).queryByTestId('host-in-use'), 'no row is marked as in use').toBeNull()
    expect(within(rows).getAllByTestId('use-host'), 'each row keeps the control that uses it').toHaveLength(2)

    act(() => {
      controls.setPairing({ in_use_settled: true })
    })
    expect(await screen.findByTestId('choice-unread')).toHaveTextContent(SAID)
    expect(said(), 'the sentence stands once').toHaveLength(1)
  })

  it('draws nothing of it where no row stands because the list was not read', async () => {
    await onTheComputers({ hosts: [], hosts_known: false, in_use_known: false, in_use_settled: true })
    expect(await screen.findByTestId('hosts-unread')).toHaveTextContent(LIST_UNREAD)
    expect(screen.queryByTestId('paired-hosts')).toBeNull()
    expect(said()).toHaveLength(0)
  })
})

describe('the pairing screen of a computer while which computer is in use is not known', () => {
  it('draws nothing of it: its rows have no mark and no control to use one', async () => {
    const { port, controls } = fakeHost()
    render(
      <AppProvider port={port} initialPlace={{ view: 'pairing' }}>
        <App />
      </AppProvider>
    )
    await screen.findByLabelText('Pairing code')
    act(() => {
      controls.setPairing(NOT_TOLD)
    })
    const rows = await screen.findByTestId('paired-hosts')
    expect(said()).toHaveLength(0)
    expect(within(rows).queryByTestId('host-in-use')).toBeNull()
    expect(within(rows).queryByTestId('use-host')).toBeNull()
  })
})

/** The sessions place with the connection's state, where no computer is in use. */
function sessionsWithNoComputer(port: HostPort, onOpenComputers: () => void): void {
  render(
    <AppProvider port={port}>
      <MobileSessions
        surface="ios"
        onOpen={() => undefined}
        onOpenStarted={() => undefined}
        onOpenComputers={onOpenComputers}
        connected={false}
      />
    </AppProvider>
  )
}

describe('the sessions place of a phone while which computer is in use is not known', () => {
  it('draws no title that says none is in use, and keeps the way to Computers', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse(null)
    controls.setPairing({ hosts: [STUDIO, LAPTOP], in_use_known: false, in_use_settled: true })
    const opened: string[] = []
    sessionsWithNoComputer(port, () => opened.push('computers'))

    const way = await screen.findByTestId('open-computers')
    expect(screen.queryByText('No computer in use'), 'no title claims that none is in use').toBeNull()
    expect(screen.queryByTestId('no-computer-in-use')).toBeNull()
    expect(screen.queryByText(SAID), 'no sentence takes the title place').toBeNull()
    expect(screen.queryByText('Reading the sessions…'), 'nothing is said of a read under way').toBeNull()
    await userEvent.click(way)
    expect(opened).toEqual(['computers'])

    // Once a read tells that none is in use, the title stands.
    act(() => {
      controls.setPairing({ in_use_known: true })
    })
    expect(await screen.findByTestId('no-computer-in-use')).toHaveTextContent('No computer in use')
  })
})

describe('the sessions place of a phone where a read names the computer in use but the connection holds none', () => {
  it('draws no title that says none is in use, and keeps the way to Computers', async () => {
    const { port, controls } = fakeHost()
    // The pairing is told first: a host that the test named follows the pairing, and here the
    // connection holds none while the read names the studio.
    controls.setPairing({ hosts: [{ ...STUDIO, in_use: true }, LAPTOP], in_use_known: true, in_use_settled: true })
    controls.setHostInUse(null)
    let pairingRead = (): void => undefined
    const pairingAnswered = new Promise<void>((resolve) => {
      pairingRead = resolve
    })
    const watched: HostPort = {
      ...port,
      pairingView: async () => {
        const answered = await port.pairingView()
        pairingRead()
        return answered
      }
    }
    sessionsWithNoComputer(watched, () => undefined)
    await act(async () => {
      await pairingAnswered
      await new Promise((resolve) => setTimeout(resolve, 0))
    })

    expect(await screen.findByTestId('open-computers'), 'the way to Computers stays').toBeInTheDocument()
    expect(screen.queryByText('No computer in use'), 'the read names a computer in use').toBeNull()
    expect(screen.queryByTestId('no-computer-in-use')).toBeNull()

    // Once the read names no computer, the title stands.
    act(() => {
      controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    })
    expect(await screen.findByTestId('no-computer-in-use')).toHaveTextContent('No computer in use')
  })
})
