/**
 * The phone's Needs you place while the owner's visit could not read the list of hosts: it does not
 * say that nothing needs the person, draws no count of none, and says it again once a visit reads
 * the list.
 *
 * The scripted host stands in for native code and gives the owner's view native code would give.
 */

import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
})

describe('the needs you place of a phone while the owner visit could not read the list of hosts', () => {
  it('does not say that nothing needs the person, and says it again once the list is read', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({})
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    // The line is drawn while the visit read the list: it is what is held back below.
    await screen.findByText('Nothing needs you.')

    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: false })
    })
    await waitFor(() => {
      expect(screen.queryByText('Nothing needs you.'), 'no line says that nothing needs the person').toBeNull()
    })
    expect(document.querySelector('.m-tab-badge'), 'no count of none is drawn').toBeNull()

    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    })
    expect(await screen.findByText('Nothing needs you.')).toBeInTheDocument()
  })
})
