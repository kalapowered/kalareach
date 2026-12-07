/**
 * The computers place of a phone: one card for each paired computer, in plain words, and a computer
 * that is out of contact drawn as offline and never as failed.
 */

import { cleanup, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostRow, OtherHost } from '../../src/host/port'
import { MobileHosts } from '../../src/mobile/views/Places'

afterEach(() => {
  cleanup()
})

const STUDIO: HostRow = {
  reference: 'studio-reference',
  in_use: true,
  name: 'studio',
  mark: '3fa9-1c07-b2e4-77ab',
  owner: true,
  authority: 'view sessions',
  grant_expires_at_ms: null,
  in_contact: true
}

const LAPTOP: HostRow = {
  ...STUDIO,
  reference: 'laptop-reference',
  in_use: false,
  name: 'laptop',
  mark: '41b2-9c0d-77e1-02aa',
  in_contact: false
}

describe('the computers place of a phone', () => {
  it('draws a computer that is out of contact as offline, and never as failed', async () => {
    const { port, controls } = fakeHost()
    const lost: OtherHost = {
      reference: LAPTOP.reference,
      name: 'laptop',
      contact: {
        state: 'out_of_contact',
        since_ms: Date.now() - 18 * 60_000,
        escalates_at_ms: Date.now() + 3_600_000
      },
      inbox_epoch: 1
    }
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    controls.setOtherHosts([lost])
    render(
      <AppProvider port={port}>
        <MobileHosts surface="ios" connected environmentId={null} />
      </AppProvider>
    )
    const cards = await screen.findByTestId('computer-cards')
    // The words arrive with the read of the other computers; the card's state is checked on its
    // own value as soon as they stand.
    await waitFor(() => {
      expect(cards.textContent).toContain('Offline for 18 minutes')
    })
    const card = [...cards.querySelectorAll('li')].find((each) => each.textContent?.includes('laptop'))
    expect(card?.getAttribute('data-status')).toBe('offline')
    // Nothing on the page is drawn as a failure: not the card, not its pill, not a line of words.
    expect(document.querySelector('[data-status="failed"]')).toBeNull()
    expect(document.querySelector('.danger-text, .btn-danger')).toBeNull()
  })

  it('says a computer’s name, system, sessions and state in plain words', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing({ hosts: [STUDIO] })
    render(
      <AppProvider port={port}>
        <MobileHosts surface="ios" connected environmentId={null} />
      </AppProvider>
    )
    const card = await screen.findByTestId('host-in-use')
    await waitFor(() => {
      expect(card).toHaveTextContent('macOS · 3 sessions · In use')
    })
    expect(card).toHaveTextContent('studio')
    expect(card).toHaveTextContent('Connected')
  })
})
