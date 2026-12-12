/**
 * What the pairing screen says of the list of computers it is paired with: nothing where the list
 * was read, whether it holds computers or none, and one sentence in place of the list where the
 * list could not be read. An unread list is never drawn as a list with no computer in it.
 *
 * The scripted host stands in for native code: it publishes the view native code sends, and what is
 * drawn is what the person reads.
 */

import { describe, expect, it } from 'vitest'
import { act, render, screen, waitFor } from '@testing-library/react'

import { App } from '../src/App'
import { AppProvider } from '../src/app/state'
import { fakeHost, type FakeHostControls } from '../src/host/fake'
import type { HostRow } from '../src/host/port'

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

const UNREAD = 'This computer could not read its list of computers.'

async function start(): Promise<{ controls: FakeHostControls }> {
  const { port, controls } = fakeHost()
  render(
    <AppProvider port={port} initialPlace={{ view: 'pairing' }}>
      <App />
    </AppProvider>
  )
  await screen.findByLabelText('Pairing code')
  return { controls }
}

describe('the pairing screen and the list of computers', () => {
  it('says nothing where the list was read and holds no computer', async () => {
    const { controls } = await start()
    act(() => {
      controls.setPairing({ hosts: [], hosts_known: true })
    })
    expect(screen.queryByTestId('hosts-unread')).toBeNull()
    expect(screen.queryByTestId('paired-hosts')).toBeNull()
  })

  it('says one sentence in place of the list where the list could not be read', async () => {
    const { controls } = await start()
    act(() => {
      controls.setPairing({ hosts: [], hosts_known: false })
    })
    const said = await screen.findByTestId('hosts-unread')
    expect(said.textContent).toBe(UNREAD)
    expect(screen.queryByTestId('paired-hosts')).toBeNull()
  })

  it('drops the sentence and shows the list once a later view reads it', async () => {
    const { controls } = await start()
    act(() => {
      controls.setPairing({ hosts: [], hosts_known: false })
    })
    await screen.findByTestId('hosts-unread')
    act(() => {
      controls.setPairing({ hosts: [STUDIO], hosts_known: true })
    })
    await screen.findByTestId('paired-hosts')
    await waitFor(() => expect(screen.queryByTestId('hosts-unread')).toBeNull())
  })
})
