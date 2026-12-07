/**
 * What this build of the phone leaves out: no control for the voice call can be reached, by a
 * person or by a screen reader, in the sessions place or on a page that is loaded while a call is
 * held.
 */

import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
})

describe('the features this build of the phone leaves out', () => {
  it('reaches no control of a feature this build leaves out', async () => {
    const { port, controls } = fakeHost()
    controls.holdAVoiceCall()
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" />
      </AppProvider>
    )
    // A held call does not take the page to the voice screen.
    expect(await screen.findByRole('heading', { name: 'Needs you' })).toBeInTheDocument()
    await act(async () => {
      await port.voiceCallState()
    })
    await userEvent.click(await screen.findByRole('button', { name: 'Sessions' }))
    await waitFor(() => {
      expect(screen.getAllByTestId('status-pill').length).toBeGreaterThan(0)
    })
    expect(screen.queryByTestId('voice-entry')).toBeNull()
    expect(screen.queryByText('Talk to your host')).toBeNull()
    expect(screen.queryByRole('button', { name: /voice/i })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Mute microphone' })).toBeNull()
  })
})
