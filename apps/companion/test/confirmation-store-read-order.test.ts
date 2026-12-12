/**
 * What the confirmations' store does with a read's answer and the events heard around it. An event
 * heard before the read began never drops the read's answer, and an event heard after the read began
 * always does.
 *
 * The scripted host stands in for native code. The request that an event tells and the request that
 * a read tells have references of their own, so each case shows which of the two the store holds.
 */

import { describe, expect, it } from 'vitest'

import { fakeHost } from '../src/host/fake'
import type { ConfirmationRequest, HostPort, OwnerView } from '../src/host/port'
import { ConfirmationStore } from '../src/pairing/confirmationStore'

function requestOf(reference: string): ConfirmationRequest {
  return {
    reference,
    host_name: 'studio',
    title: 'Add a device',
    detail: null,
    value: null,
    facts: [],
    notice: null,
    statement: null,
    placement: null,
    reading: null,
    expires_at_ms: Date.now() + 600_000,
    checkable: true
  }
}

/** What an event tells. */
const EVENT: OwnerView = { ceremony: 'touch_id', requests: [requestOf('from-the-event')], hosts_known: true }

/** What a read tells. */
const READ: OwnerView = { ceremony: 'touch_id', requests: [requestOf('from-the-read')], hosts_known: true }

/** Lets the registration of the listener and the read that follows it begin. */
async function settle(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 0))
}

/** The references of the requests the store shows. */
function shownBy(store: ConfirmationStore): string[] {
  return store.current().shown.map((request) => request.reference)
}

describe('the confirmations store, with the read and the events around it', () => {
  it('shows the read where the event was heard before the read began', async () => {
    const { port, controls } = fakeHost()
    controls.setConfirmations(READ)
    // A registration that completes late: the event reaches the listener before the read begins.
    const late: HostPort = {
      ...port,
      onConfirmations: (listener) => {
        listener(EVENT)
        return port.onConfirmations(listener)
      }
    }
    const store = new ConfirmationStore(late, () => undefined)
    const unsubscribe = store.subscribe(() => undefined)
    await settle()
    expect(shownBy(store), 'the older event is not shown over the read').toEqual(['from-the-read'])
    unsubscribe()
  })

  it('shows the event where the event was heard after the read began', async () => {
    const { port, controls } = fakeHost()
    controls.setConfirmations(READ)
    // The read begins with what the host holds now, and answers after the event.
    let release!: () => void
    const gate = new Promise<void>((resolve) => {
      release = resolve
    })
    const held: HostPort = {
      ...port,
      ownerConfirmations: () => {
        const began = port.ownerConfirmations()
        return gate.then(() => began)
      }
    }
    const store = new ConfirmationStore(held, () => undefined)
    const unsubscribe = store.subscribe(() => undefined)
    await settle()
    controls.setConfirmations(EVENT)
    expect(shownBy(store), 'the event is shown while the read is held').toEqual(['from-the-event'])
    release()
    await settle()
    expect(shownBy(store), 'the event stands over the older read').toEqual(['from-the-event'])
    unsubscribe()
  })
})
