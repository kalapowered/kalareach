/**
 * The phone's Needs you place while the owner's visit could not read the list of hosts: it does not
 * say that nothing needs the person, draws no count of none, and says it again once a visit reads
 * the list. The same holds while the page holds no view of the owner at all.
 *
 * The scripted host stands in for native code and gives the owner's view native code would give.
 */

import { act, cleanup, render, renderHook, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort, OwnerView } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { NeedsYouReader, useNeedsYouCount } from '../../src/mobile/model/needs-you-reader'

afterEach(() => {
  cleanup()
})

/** The port, and a promise that settles once the inbox has been read through it. */
function watchingTheInbox(port: HostPort): { readonly port: HostPort; readonly read: Promise<void> } {
  let told = (): void => undefined
  const read = new Promise<void>((resolve) => {
    told = resolve
  })
  return {
    read,
    port: {
      ...port,
      attentionRead: async (params) => {
        const answered = await port.attentionRead(params)
        told()
        return answered
      }
    }
  }
}

/** Lets the inbox be read and drawn. */
async function untilTheInboxIsRead(read: Promise<void>): Promise<void> {
  await act(async () => {
    await read
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

describe('the needs you place of a phone while the owner visit could not read the list of hosts', () => {
  it('distinguishes an unknown count from a known zero', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({})
    const { result } = renderHook(useNeedsYouCount, {
      wrapper: ({ children }) => (
        <AppProvider port={port}>
          <NeedsYouReader>{children}</NeedsYouReader>
        </AppProvider>
      )
    })
    expect(result.current).toBeNull()
    const update = (hosts_known: boolean) => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known })
    }
    await act(async () => update(true))
    expect(result.current).toBe(0)
    act(() => update(false))
    expect(result.current).toBeNull()
    act(() => update(true))
    expect(result.current).toBe(0)
  })

  it('does not say that nothing needs the person, and says it again once the list is read', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({})
    controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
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
    const watched = watchingTheInbox(port)
    // The owner's view never answers.
    const withoutOwner: HostPort = {
      ...watched.port,
      ownerConfirmations: () => new Promise<OwnerView>(() => undefined)
    }
    render(
      <AppProvider port={withoutOwner}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await untilTheInboxIsRead(watched.read)
    expect(screen.queryByText('Nothing needs you.'), 'no view of the owner shows that nothing waits').toBeNull()
    expect(document.querySelector('.m-tab-badge'), 'no count of none is drawn').toBeNull()

    // The first view of the owner that reads the list of hosts brings the line.
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    })
    expect(await screen.findByText('Nothing needs you.')).toBeInTheDocument()
  })

  it('does not say that nothing needs the person before the first visit of the owner has ended', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({})
    const watched = watchingTheInbox(port)
    render(
      <AppProvider port={watched.port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    // The scripted host starts as native code does: no visit has read the list of hosts yet.
    await untilTheInboxIsRead(watched.read)
    expect(screen.queryByText('Nothing needs you.'), 'a pending first visit shows that nothing waits').toBeNull()
    expect(document.querySelector('.m-tab-badge'), 'no count of none is drawn').toBeNull()

    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    })
    expect(await screen.findByText('Nothing needs you.')).toBeInTheDocument()
  })
})
