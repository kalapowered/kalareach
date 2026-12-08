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
import { Shell } from '../../src/mobile/entry'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
  window.history.pushState({}, '', '/')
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
    // The state of the held call has been read once this returns, and a page that opened the voice
    // screen on it would show it now: nothing of that screen is in the document, whatever else is.
    await act(async () => {
      await port.voiceCallState()
    })
    expect(screen.queryByRole('heading', { name: 'Voice' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Mute microphone' })).toBeNull()
    expect(screen.queryByTestId('voice-entry')).toBeNull()
    // The page stays where it was, and the sessions place has no way into the voice screen.
    expect(await screen.findByRole('heading', { name: 'Needs you' })).toBeInTheDocument()
    await userEvent.click(await screen.findByRole('button', { name: 'Sessions' }))
    await waitFor(() => {
      expect(screen.getAllByTestId('status-pill').length).toBeGreaterThan(0)
    })
    expect(screen.queryByTestId('voice-entry')).toBeNull()
    expect(screen.queryByText('Talk to your host')).toBeNull()
    expect(screen.queryByRole('button', { name: /voice/i })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Mute microphone' })).toBeNull()
  })

  for (const address of ['?surface=ios&tab=voice', '?surface=ios&view=voice']) {
    it(`opens the places, with no control of voice and no voice start, at ${address}`, async () => {
      window.history.pushState({}, '', `/${address}`)
      const { port, controls } = fakeHost()
      render(
        <AppProvider port={port}>
          <Shell surface="ios" firstRun={false} />
        </AppProvider>
      )
      // The entry opens what it opens with no such word: the place that stands first is drawn.
      await screen.findByRole('heading', { name: 'Needs you' })
      expect(controls.voiceStarts.length).toBe(0)
      expect(screen.queryAllByRole('button', { name: /voice|mute microphone/i }).length).toBe(0)
      expect(screen.queryAllByTestId('voice-entry').length).toBe(0)
      expect(screen.queryAllByRole('heading', { name: 'Voice' }).length).toBe(0)
    })
  }
})
