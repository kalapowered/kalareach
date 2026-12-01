/**
 * What the pairing screen says when the managed relay does not support this version of the
 * application: that this build is the one to change, the paths that work meanwhile as this
 * application worded them, and no wait, because updating is not a matter of time.
 *
 * The scripted host stands in for native code: it publishes the failure native code sends, and what
 * is drawn is what the person reads. Each case asserts the facts a person needs, not whole
 * sentences.
 */

import { describe, expect, it } from 'vitest'
import { act, render, screen, within } from '@testing-library/react'

import { App } from '../src/App'
import { AppProvider } from '../src/app/state'
import { fakeHost, type FakeHostControls } from '../src/host/fake'
import type { AttemptState, PairingFailure } from '../src/host/port'
import { PURCHASE_WORDS } from './purchase-words'

function start(): { controls: FakeHostControls } {
  const { port, controls } = fakeHost()
  render(
    <AppProvider port={port} initialPlace={{ view: 'pairing' }}>
      <App />
    </AppProvider>
  )
  return { controls }
}

function attempt(controls: FakeHostControls, state: AttemptState): void {
  act(() => {
    controls.setPairing({ state })
  })
}

function skew(
  extra: Partial<Pick<PairingFailure, 'alternatives' | 'invitation_spent'>> = {},
  mode: 'code' | 'direct' = 'code'
): AttemptState {
  return {
    state: 'ended',
    failure: { kind: 'release_skew', tries_left: null, ...extra },
    mode,
    service: null
  }
}

/** The paths that work without the managed relay, as this application words them, in order. */
const OWN_PATHS = [
  'A direct connection between the devices, which needs no managed relay.',
  "A relay that the host's owner runs. The host must name it in its configuration and use no managed relay. A new invitation from that host then names it.",
  "A discovery server that the host's owner runs."
]

/** What a person is told of the paths, or null when the screen shows no list. */
function listed(): { heading: string | null; paths: string[] } | null {
  const list = screen.queryByRole('list', { name: 'Until then:' })
  if (list === null) return null
  return {
    heading: screen.getByTestId('failure-alternatives').querySelector('p')?.textContent ?? null,
    paths: within(list)
      .getAllByRole('listitem')
      .map((item) => item.textContent ?? '')
  }
}

async function sentence(): Promise<string> {
  return (await screen.findByTestId('failure-sentence')).textContent ?? ''
}

/** Updating is not a matter of time, so no sentence gives a wait. */
function expectNoWait(said: string): void {
  expect(said).not.toMatch(/in about|second|minute|hour/)
}

// KR-REQ-17.32: no word of what a person reads, the sentence and the buttons alike, is about
// price, a plan, buying or a subscription: the suite's one list of such words.
function expectNoWordOfPurchase(said: string): void {
  const action = screen.getByTestId('failure-action').textContent ?? ''
  const text = `${said} ${action}`.toLowerCase()
  for (const word of PURCHASE_WORDS) expect(text, word).not.toContain(word)
}

describe('a pairing that the managed relay refused because it does not support this version', () => {
  // KR-REQ-17.46
  it('says the managed relay does not support this version and to update on this device, with no wait', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, skew({ alternatives: OWN_PATHS }))
    const said = await sentence()
    expect(said).toContain('The managed relay does not support this version of KalaReach')
    expect(said).toContain('Update KalaReach on this device')
    expect(said).toContain('then try again')
    expect(said).not.toContain('can no longer be used')
    expectNoWait(said)
    expect(screen.getByTestId('failure-action').textContent).toBe('Try again')
    expectNoWordOfPurchase(said)
  })

  // KR-REQ-17.46: the words are this application's own, and show as received, in the order given.
  it('lists the paths once under "Until then:", each as received and in order, and none for an empty list', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, skew({ alternatives: OWN_PATHS }))
    await sentence()
    expect(listed()).toEqual({ heading: 'Until then:', paths: OWN_PATHS })
    expect(screen.getAllByText('Until then:')).toHaveLength(1)

    // No path named is no list, and a list that arrives empty is no list.
    for (const extra of [{}, { alternatives: [] }]) {
      attempt(controls, skew(extra))
      expect(listed()).toBeNull()
      expect(screen.queryByText('Until then:')).toBeNull()
      expect(screen.queryByTestId('failure-alternatives')).toBeNull()
    }
  })

  // KR-REQ-17.46: the host locked the invitation before the attempt failed.
  it('says the invitation can no longer be used when it is spent, and offers to start again', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, skew({ alternatives: OWN_PATHS, invitation_spent: true }))
    const said = await sentence()
    expect(said).toContain('The managed relay does not support this version of KalaReach')
    expect(said).toContain('Update KalaReach on this device')
    expect(said).toContain('This invitation can no longer be used')
    expect(said).toContain('ask the host for a new invitation')
    expect(said).not.toContain('try again')
    expectNoWait(said)
    expect(screen.getByTestId('failure-action').textContent).toBe('Start again')
    expectNoWordOfPurchase(said)
  })

  // A direct invitation reaches no service and holds no code: it is brought in again, and native
  // code lets it go, so it is never said to be spent.
  it('says the same to a direct invitation, which is tried again only by bringing it in again', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, skew({ alternatives: OWN_PATHS }))
    const inCode = await sentence()

    attempt(controls, skew({ alternatives: OWN_PATHS }, 'direct'))
    const said = await sentence()
    expect(said).toContain('The managed relay does not support this version of KalaReach')
    expect(said).toBe(inCode)
    expect(screen.getByTestId('failure-action').textContent).toBe('Paste again')

    attempt(controls, skew({ invitation_spent: true }, 'direct'))
    expect(await sentence()).not.toContain('can no longer be used')
  })
})
