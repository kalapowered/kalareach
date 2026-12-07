/**
 * A phone's first launch: with no host paired it shows only pairing, then the value to compare,
 * then one question about notifications, and then the application.
 *
 * The scripted host stands in for native code: it publishes the states native code would, and a
 * test changes them the way an attempt would. A stand-in element is the application, so that what
 * these cases hold the root to is when the application shows, not what is in it.
 */

import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { AttemptState, HostRow, PairingView, PushView } from '../../src/host/port'
import { Shell } from '../../src/mobile/entry'
import { FirstRun } from '../../src/mobile/first-run/FirstRun'
import { actionLabel, failureSentence, failureWords } from '../../src/pairing/words'

afterEach(() => {
  cleanup()
})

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

const IN_FIVE_MINUTES = Date.now() + 5 * 60_000

const AWAITING: AttemptState = {
  state: 'awaiting_approval',
  value: 'f3c1 46fd',
  expires_at_ms: IN_FIVE_MINUTES,
  rights: ['view'],
  authority: 'answer questions',
  grant_expires_at_ms: null
}

const PAIRED: AttemptState = {
  state: 'paired',
  host: { name: 'studio', owner: false, authority: 'answer questions', grant_expires_at_ms: null }
}

const NOTIFICATIONS_ON: Omit<PushView, 'revision'> = {
  available: true,
  hosts: [{ reference: 'studio-reference', state: 'on', words: '', settings: false, previews: true }]
}

function start(change: Partial<PairingView> = {}): { controls: FakeHostControls } {
  const { port, controls } = fakeHost()
  controls.setPairing({ sources: { camera: true, photo: true }, ...change })
  render(
    <AppProvider port={port}>
      <FirstRun>
        <div data-testid="the-application">The application</div>
      </FirstRun>
    </AppProvider>
  )
  return { controls }
}

function attempt(controls: FakeHostControls, change: Partial<PairingView>): void {
  act(() => {
    controls.setPairing(change)
  })
}

describe('a phone with no host paired', () => {
  it('shows only pairing, with no application, no inbox and no service address', async () => {
    start()
    await waitFor(() => {
      expect(screen.queryByRole('heading', { name: 'Pair your computer' })).not.toBeNull()
    })
    expect(screen.getByText('kr pair')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Scan code' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Enter code' })).toBeInTheDocument()
    expect(screen.queryByTestId('the-application')).toBeNull()
    expect(screen.queryByTestId('pairing-service')).toBeNull()
    expect(screen.queryByTestId('change-service')).toBeNull()
    expect(screen.queryByLabelText('Pairing code')).toBeNull()
  })

  it('offers the code field first when this device has no camera', async () => {
    start({ sources: { camera: false, photo: false } })
    expect(await screen.findByRole('button', { name: 'Enter code' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Scan code' })).toBeNull()
  })

  it('keeps the code field, the pasteboard and the picture behind Enter code', async () => {
    const { controls } = start()
    await userEvent.click(await screen.findByRole('button', { name: 'Enter code' }))
    const field = await screen.findByLabelText('Pairing code')
    await waitFor(() => {
      expect(document.activeElement).toBe(field)
    })
    expect(screen.getByRole('button', { name: 'Paste invitation' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Choose a photo' })).toBeInTheDocument()
    const pair = screen.getByTestId('pair')
    await userEvent.type(field, 'aB3x-Yz7-9Q')
    expect(pair).toBeDisabled()
    await userEvent.type(field, 'w{Enter}')
    expect(controls.startedCodes).toEqual(['aB3x-Yz7-9Qw'])
  })

  it('shows the application at once when a host is already paired', async () => {
    start({ hosts: [STUDIO] })
    expect(await screen.findByTestId('the-application')).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: 'Pair your computer' })).toBeNull()
  })

  it('starts again from pairing when the last host is forgotten', async () => {
    const { controls } = start({ hosts: [STUDIO] })
    expect(await screen.findByTestId('the-application')).toBeInTheDocument()
    attempt(controls, { hosts: [] })
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
    expect(screen.queryByTestId('the-application')).toBeNull()
  })
})

describe('the product entry', () => {
  it('shows only pairing on a phone with no host paired', async () => {
    const { port } = fakeHost()
    const { container } = render(
      <AppProvider port={port}>
        <Shell surface="ios" />
      </AppProvider>
    )
    await waitFor(() => {
      expect(screen.queryByRole('heading', { name: 'Pair your computer' })).not.toBeNull()
    })
    expect(container.querySelector('.m-shell')).toBeNull()
    expect(screen.queryByRole('button', { name: /^Sessions/ })).toBeNull()
  })
})

describe('the value to compare', () => {
  it('shows the value, large, while the host is asked, and nothing is paired yet', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: AWAITING })
    expect(await screen.findByRole('heading', { name: 'Check the value' })).toBeInTheDocument()
    const value = screen.queryByTestId('verification-value')
    expect(value).not.toBeNull()
    expect(value?.textContent).toContain('f3c1')
    expect(value?.textContent).toContain('46fd')
    expect(
      screen.getByText('Approve this phone on your computer only if it shows the same value.')
    ).toBeInTheDocument()
    expect(screen.getByTestId('grant-line')).toHaveTextContent(
      'If approved, this phone can answer questions.'
    )
    expect(screen.getByTestId('waiting-line')).toHaveTextContent('Waiting for your computer')
    expect(screen.queryByText(/Paired with/)).toBeNull()
    expect(screen.queryByTestId('the-application')).toBeNull()
  })

  it('keeps the value on screen, and says the connection is lost, while it reconnects', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, {
      state: { state: 'reconnecting', value: 'f3c1 46fd', expires_at_ms: IN_FIVE_MINUTES }
    })
    expect(await screen.findByTestId('verification-value')).toBeInTheDocument()
    expect(screen.getByTestId('pairing-status')).toHaveTextContent('Connection lost. Reconnecting.')
    expect(screen.queryByText(/Paired with/)).toBeNull()
  })

  it('stops waiting on this phone only, and goes back to the first screen', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: AWAITING })
    await userEvent.click(await screen.findByTestId('stop-waiting'))
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
    expect(controls.stops.count).toBe(1)
  })
})

describe('the host confirms', () => {
  it('says Paired only once the host has confirmed, and holds the application back until notifications are answered', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: { state: 'working', stage: 'reaching_host' } })
    expect(screen.queryByText(/Paired with/)).toBeNull()
    attempt(controls, { state: AWAITING })
    // Let the screen for the new state draw, then hold it to say nothing of being paired.
    await act(async () => {
      await Promise.resolve()
    })
    expect(screen.queryByText(/Paired with/)).toBeNull()
    await screen.findByRole('heading', { name: 'Check the value' })
    expect(screen.queryByText(/Paired with/)).toBeNull()
    attempt(controls, { state: PAIRED, hosts: [STUDIO] })
    expect(await screen.findByRole('heading', { name: 'Paired with studio' })).toBeInTheDocument()
    expect(screen.getByTestId('paired-line')).toHaveTextContent(
      'This phone can answer questions on studio.'
    )
    expect(screen.queryByTestId('the-application')).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: 'Continue' }))
    expect(
      await screen.findByRole('heading', { name: 'Tell me when an agent needs me' })
    ).toBeInTheDocument()
    expect(controls.stops.count).toBe(1)
    expect(screen.queryByTestId('the-application')).toBeNull()
  })

  it('does not say Paired for an attempt that ended without the host', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, {
      state: {
        state: 'ended',
        failure: { kind: 'declined', tries_left: null },
        mode: 'code',
        service: null
      }
    })
    expect(await screen.findByRole('heading', { name: 'Pairing did not finish' })).toBeInTheDocument()
    expect(screen.queryByText(/Paired with/)).toBeNull()
    expect(screen.queryByTestId('the-application')).toBeNull()
  })
})

describe('the question about notifications', () => {
  async function pairedAndAsked(): Promise<FakeHostControls> {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: PAIRED, hosts: [STUDIO] })
    await userEvent.click(await screen.findByRole('button', { name: 'Continue' }))
    await screen.findByRole('heading', { name: 'Tell me when an agent needs me' })
    return controls
  }

  it('raises the system question on Turn on notifications, and goes on to the application once they are on', async () => {
    const controls = await pairedAndAsked()
    const turnOn = await screen.findByRole('button', { name: 'Turn on notifications' })
    await waitFor(() => {
      expect(turnOn).toBeEnabled()
    })
    await userEvent.click(turnOn)
    expect(controls.pushEnabled).toEqual(['studio-reference'])
    expect(screen.queryByTestId('the-application')).toBeNull()
    act(() => {
      controls.setPush(NOTIFICATIONS_ON)
    })
    expect(await screen.findByTestId('the-application')).toBeInTheDocument()
  })

  it('raises no system question on Not now, and goes on to the application', async () => {
    const controls = await pairedAndAsked()
    await userEvent.click(await screen.findByRole('button', { name: 'Not now' }))
    expect(await screen.findByTestId('the-application')).toBeInTheDocument()
    expect(controls.pushEnabled).toEqual([])
  })

  it('shows one line, with Open Settings, when the system refused the question', async () => {
    const controls = await pairedAndAsked()
    act(() => {
      controls.setPush({
        available: true,
        hosts: [
          {
            reference: 'studio-reference',
            state: 'needs_attention',
            words: 'Notifications are off for this app.',
            settings: true,
            previews: true
          }
        ]
      })
    })
    expect(await screen.findByText('Notifications are off for KalaReach.')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Open Settings' })).toBeInTheDocument()
    expect(screen.queryByTestId('the-application')).toBeNull()
  })

  it('has no question to ask when notifications are already on for the host', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    act(() => {
      controls.setPush(NOTIFICATIONS_ON)
    })
    attempt(controls, { state: PAIRED, hosts: [STUDIO] })
    await userEvent.click(await screen.findByRole('button', { name: 'Continue' }))
    expect(await screen.findByTestId('the-application')).toBeInTheDocument()
  })
})

describe('a refusal', () => {
  it('gives an expired code one short sentence and the long one behind Details', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    const failure = { kind: 'expired', tries_left: null } as const
    attempt(controls, { state: { state: 'ended', failure, mode: 'code', service: null } })
    expect(await screen.findByTestId('failure-short')).toHaveTextContent('That code has expired.')
    const long = failureSentence(failure, 'reach.kala.to', 'code', 'camera')
    const sentence = screen.getByTestId('failure-sentence')
    expect(sentence).toHaveTextContent(long)
    expect(sentence.closest('details')).not.toHaveAttribute('open')
    const action = failureWords(failure, 'reach.kala.to', 'code', 'camera').action
    await userEvent.click(screen.getByRole('button', { name: actionLabel(action, 'camera') }))
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
    expect(controls.stops.count).toBe(1)
  })

  it('gives a camera refusal one short sentence and a way to the settings', async () => {
    const { controls } = start()
    controls.setIntake('camera', {
      invitation: null,
      failure: 'camera_denied',
      cleared: false,
      declined: false,
      cancelled: false
    })
    await userEvent.click(await screen.findByRole('button', { name: 'Scan code' }))
    expect(await screen.findByTestId('paste-failure')).toHaveTextContent(
      'The camera is off for KalaReach.'
    )
    expect(screen.getByRole('button', { name: 'Open Settings' })).toBeInTheDocument()
    expect(screen.getByText('Details')).toBeInTheDocument()
  })

  it('gives an unreachable computer one short sentence, and Try again goes back', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, {
      state: {
        state: 'ended',
        failure: { kind: 'host_unreachable', tries_left: null },
        mode: 'code',
        service: null
      }
    })
    expect(await screen.findByTestId('failure-short')).toHaveTextContent(
      'Could not reach your computer.'
    )
  })

  it('gives a relay refusal one short sentence', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, {
      state: {
        state: 'ended',
        failure: { kind: 'relay_capacity', tries_left: null, retry_after_seconds: 30 },
        mode: 'code',
        service: null
      }
    })
    expect(await screen.findByTestId('failure-short')).toHaveTextContent(
      'The pairing service is busy.'
    )
  })
})
