/**
 * A phone's first launch while no list of paired computers was read: it says that the list could not
 * be read, starts no pairing walk, and goes on as it does once a read succeeds. A list that was read
 * stays, and a walk that has begun is not stopped by a later read that fails.
 *
 * The scripted host stands in for native code and gives the views native code would give.
 */

import { act, cleanup, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostRow, PairingView } from '../../src/host/port'
import { FirstRun } from '../../src/mobile/first-run/FirstRun'

afterEach(() => {
  cleanup()
})

const LIST_UNREAD = 'This phone could not read its list of computers.'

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

function start(change: Partial<PairingView>): { controls: FakeHostControls } {
  const { port, controls } = fakeHost()
  controls.setPairing({ sources: { camera: true, photo: true }, ...change })
  render(
    <AppProvider port={port}>
      <FirstRun surface="ios">
        <div data-testid="the-application">The application</div>
      </FirstRun>
    </AppProvider>
  )
  return { controls }
}

describe('the first run of a phone while no list of computers was read', () => {
  it('says that the list could not be read, and starts no pairing walk', async () => {
    start({ hosts: [], hosts_known: false, in_use_known: false })
    const line = await screen.findByTestId('hosts-unread')
    expect(line.textContent).toBe(LIST_UNREAD)
    expect(line.textContent, 'a phone does not call itself a computer').not.toContain('This computer')
    expect(screen.queryByRole('heading', { name: 'Pair your computer' }), 'no walk starts').toBeNull()
    expect(screen.queryByRole('button', { name: 'Enter code' })).toBeNull()
    expect(screen.queryByTestId('the-application')).toBeNull()
  })

  it('goes on as it does once a read shows that no computer is paired', async () => {
    const { controls } = start({ hosts: [], hosts_known: false })
    await screen.findByTestId('hosts-unread')
    act(() => {
      controls.setPairing({ hosts: [], hosts_known: true })
    })
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
    expect(screen.queryByTestId('hosts-unread')).toBeNull()
  })

  it('goes on to the application once a read shows a computer', async () => {
    const { controls } = start({ hosts: [], hosts_known: false })
    await screen.findByTestId('hosts-unread')
    act(() => {
      controls.setPairing({ hosts: [STUDIO], hosts_known: true })
    })
    expect(await screen.findByTestId('the-application')).toBeInTheDocument()
    expect(screen.queryByTestId('hosts-unread')).toBeNull()
  })

  it('does not stop a walk that has begun', async () => {
    const { controls } = start({})
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
    act(() => {
      controls.setPairing({ hosts: [], hosts_known: false })
    })
    expect(screen.getByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
    expect(screen.queryByTestId('hosts-unread')).toBeNull()
    expect(screen.queryByTestId('the-application')).toBeNull()
  })

  it('keeps the application where a list was read and a later read could not read it', async () => {
    const { controls } = start({ hosts: [STUDIO] })
    expect(await screen.findByTestId('the-application')).toBeInTheDocument()
    act(() => {
      controls.setPairing({ hosts: [], hosts_known: false })
    })
    expect(screen.getByTestId('the-application')).toBeInTheDocument()
    expect(screen.queryByTestId('hosts-unread')).toBeNull()
  })
})
