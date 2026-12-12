/**
 * The phone's Needs you place while the owner's visit could not read the list of hosts: it does not
 * say that nothing needs the person, draws no count of none, and says it again once a visit reads
 * the list. The same holds while the page holds no view of the owner at all.
 *
 * The scripted host stands in for native code and gives the owner's view native code would give.
 */

import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort, OwnerView } from '../../src/host/port'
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

  it('does not say that nothing needs the person while the page holds no view of the owner', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({})
    let inboxRead = (): void => undefined
    const inboxAnswered = new Promise<void>((resolve) => {
      inboxRead = resolve
    })
    // The owner's view never answers, and the inbox is told when it has been read.
    const withoutOwner: HostPort = {
      ...port,
      ownerConfirmations: () => new Promise<OwnerView>(() => undefined),
      attentionRead: async (params) => {
        const answered = await port.attentionRead(params)
        inboxRead()
        return answered
      }
    }
    render(
      <AppProvider port={withoutOwner}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await act(async () => {
      await inboxAnswered
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(screen.queryByText('Nothing needs you.'), 'no view of the owner shows that nothing waits').toBeNull()
    expect(document.querySelector('.m-tab-badge'), 'no count of none is drawn').toBeNull()

    // The first view of the owner that reads the list of hosts brings the line.
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    })
    expect(await screen.findByText('Nothing needs you.')).toBeInTheDocument()
  })
})
