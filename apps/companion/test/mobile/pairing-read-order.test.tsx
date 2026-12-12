/**
 * What each holder of the pairing view does with a read's answer and the events heard around it: the
 * first launch, the data of the places and the pairing flow. An event that was heard before the read
 * began never drops the read's answer, and an event that was heard after the read began always does.
 *
 * The scripted host stands in for native code. Each case holds what is drawn from the event, and what
 * is drawn from the read.
 */

import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort, HostRow, PairingView } from '../../src/host/port'
import { FirstRun } from '../../src/mobile/first-run/FirstRun'
import { usePairedComputers } from '../../src/mobile/places/data'
import { PairingFlow } from '../../src/pairing/PairingFlow'

afterEach(() => {
  cleanup()
})

const STUDIO: HostRow = {
  reference: 'studio-reference',
  in_use: true,
  name: 'studio',
  mark: '3fa9-1c07-b2e4-77ab',
  owner: false,
  authority: 'answer questions',
  grant_expires_at_ms: null,
  in_contact: true
}

/** What a read tells: one computer paired, in use, and the choice known. */
const READ: Partial<PairingView> = {
  hosts: [STUDIO],
  hosts_known: true,
  in_use_known: true,
  in_use_settled: true
}

/** What an event tells: the list of computers could not be read. */
const EVENT: Partial<PairingView> = { hosts: [], hosts_known: false, in_use_known: false, in_use_settled: true }

/** The places' data, drawn as one line: the computers named, and what the read showed of the choice. */
function Probe(): ReactNode {
  const { hosts, choice } = usePairedComputers()
  const named =
    hosts === null ? 'none' : hosts === 'unavailable' ? 'unavailable' : hosts.map((each) => each.name).join(',')
  return <p data-testid="probe">{`${named} / ${choice}`}</p>
}

interface Holder {
  readonly name: string
  readonly tree: (port: HostPort) => ReactNode
  /** Whether what the event told is drawn. */
  readonly eventDrawn: () => boolean
  /** Whether what the read told is drawn. */
  readonly readDrawn: () => boolean
}

const HOLDERS: readonly Holder[] = [
  {
    name: 'the first launch',
    tree: (port) => (
      <AppProvider port={port}>
        <FirstRun surface="ios">
          <div data-testid="the-application">The application</div>
        </FirstRun>
      </AppProvider>
    ),
    eventDrawn: () => screen.queryByTestId('hosts-unread') !== null,
    readDrawn: () => screen.queryByTestId('the-application') !== null
  },
  {
    name: 'the data of the places',
    tree: (port) => (
      <AppProvider port={port}>
        <Probe />
      </AppProvider>
    ),
    eventDrawn: () => screen.queryByTestId('probe')?.textContent === 'unavailable / unread',
    readDrawn: () => screen.queryByTestId('probe')?.textContent === 'studio / known'
  },
  {
    name: 'the pairing flow',
    tree: (port) => (
      <AppProvider port={port}>
        <PairingFlow device="phone" />
      </AppProvider>
    ),
    eventDrawn: () => screen.queryByTestId('hosts-unread') !== null,
    readDrawn: () => screen.queryByTestId('paired-hosts') !== null
  }
]

/** Lets the registration of the listener and the read that follows it begin. */
async function settle(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

describe.each(HOLDERS)('$name, with the read and the events around it', (holder) => {
  it('draws the read where the event was heard before the read began', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing(READ)
    const answer = await port.pairingView()
    // A registration that completes late: the event reaches the listener before the read begins.
    const late: HostPort = {
      ...port,
      onPairing: (listener) => {
        listener({ ...answer, ...EVENT })
        return port.onPairing(listener)
      }
    }
    render(holder.tree(late))
    await waitFor(() => {
      expect(holder.readDrawn()).toBe(true)
    })
    expect(holder.eventDrawn(), 'the older event is not drawn over the read').toBe(false)
  })

  it('draws the event where the event was heard after the read began', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing(READ)
    // The read begins with what the host holds now, and answers after the event.
    const release = controls.holdPairingView()
    render(holder.tree(port))
    await settle()
    act(() => {
      controls.setPairing(EVENT)
    })
    await waitFor(() => {
      expect(holder.eventDrawn()).toBe(true)
    })
    await act(async () => {
      release()
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(holder.eventDrawn(), 'the event stands over the older read').toBe(true)
    expect(holder.readDrawn(), 'the read that began before the event is let go').toBe(false)
  })

  it.each(['before', 'after'])('rejects a read with an event %s its start', async (order) => {
    const { port, controls } = fakeHost()
    controls.setPairing(READ)
    const paired = await port.pairingView()
    const flow = holder.name === 'the pairing flow'
    const places = holder.name === 'the data of the places'
    const event = flow ? { unavailable: 'Event failure' } : paired
    let publish!: () => void
    let reject!: () => void
    render(holder.tree({
      ...port,
      onPairing: (listener) => {
        publish = () => listener(event)
        if (order === 'before') publish()
        return port.onPairing(listener)
      },
      pairingView: () => new Promise((_, fail) => {
        reject = () => fail(new Error('Read failure'))
      })
    }))
    await settle()
    expect(reject).toBeDefined()
    if (order === 'after') act(publish)
    if (flow) expect(screen.getByTestId('records-failure')).toHaveTextContent('Event failure')
    else expect(holder.readDrawn()).toBe(true)
    await act(async () => {
      reject()
    })
    if (flow) {
      expect(screen.getByTestId('records-failure')).toHaveTextContent(
        order === 'before' ? 'Read failure' : 'Event failure'
      )
    } else if (places && order === 'before') {
      expect(screen.getByTestId('probe')).toHaveTextContent('unavailable / waiting')
    } else {
      // First launch keeps a list it has already read, even on a current failure.
      expect(holder.readDrawn()).toBe(true)
    }
  })
})
