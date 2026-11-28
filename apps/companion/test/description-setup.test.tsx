/**
 * The setup card for session descriptions.
 *
 * It shows what the host offers, with the size before anything is fetched, and asks the host to
 * start or stop the fetch and to change the two settings; it never chooses a model or an address.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { App } from '../src/App'
import { AppProvider, type Place } from '../src/app/state'
import { fakeHost } from '../src/host/fake'
import type { HostPort } from '../src/host/port'
import { PROGRESS_EVERY_MS } from '../src/setup/descriptions'

function open(port: HostPort, initialPlace: Place): void {
  render(
    <AppProvider port={port} initialPlace={initialPlace}>
      <App />
    </AppProvider>
  )
}

afterEach(() => {
  vi.useRealTimers()
})

// KR-REQ-22.01: descriptions are offered during setup, with the asset's size, a way to cancel the
// fetch and a way to turn them off, and no hosted account behind any of it.
describe('the setup card for session descriptions', () => {
  async function toHostStep() {
    await screen.findByTestId('setup-identity')
    await userEvent.click(screen.getByTestId('setup-step-host'))
    await screen.findByTestId('setup-panel-host')
  }

  it('shows the size and the sources before anything is fetched, asks for no account, and fetches nothing until asked', async () => {
    const { port, controls } = fakeHost()
    open(port, { view: 'setup' })
    await toHostStep()
    expect((await screen.findByTestId('setup-model-size')).textContent).toBe(
      '1.6 GB to download, from huggingface.co.'
    )
    expect(screen.getByTestId('setup-model')).toHaveTextContent('it needs no account')
    expect(controls.descriptionDownloads).toEqual([])
    expect(controls.descriptionConfigures).toEqual([])
  })

  it('starts the fetch when asked, shows its progress, and cancels it', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    open(port, { view: 'setup' })
    await toHostStep()
    await person.click(await screen.findByTestId('setup-model-download'))
    const progress = await screen.findByTestId('setup-model-progress')
    expect(controls.descriptionDownloads).toEqual([{ action: 'start' }])
    expect(screen.getByTestId('setup-model-status')).toHaveTextContent('Downloading')
    expect(within(progress).getByRole('progressbar', { name: 'Download progress' })).toBeInTheDocument()

    // What the host reports has arrived is what the card shows.
    act(() => {
      controls.changeDescriptionSetup({ fetched_bytes: '780659184' })
    })
    await waitFor(
      () => {
        expect(screen.getByTestId('setup-model-progress')).toHaveTextContent('50%')
      },
      { timeout: 3000 }
    )

    await person.click(screen.getByTestId('setup-model-cancel'))
    await waitFor(() => {
      expect(controls.descriptionDownloads).toEqual([{ action: 'start' }, { action: 'cancel' }])
    })
    await waitFor(() => {
      expect(screen.getByTestId('setup-model-status')).toHaveTextContent('Not downloaded')
    })
    expect(screen.queryByTestId('setup-model-cancel')).toBeNull()
    expect(screen.getByTestId('setup-model')).toHaveTextContent('nothing was kept')
  })

  it('turns descriptions on and off, and on battery, as two settings that leave each other alone', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    open(port, { view: 'setup' })
    await toHostStep()
    const enabled = await screen.findByRole('switch', { name: 'Describe my sessions' })
    const battery = screen.getByRole('switch', { name: 'Keep going on battery power' })
    expect(enabled).toHaveAttribute('aria-checked', 'false')

    await person.click(enabled)
    await waitFor(() => {
      expect(screen.getByRole('switch', { name: 'Describe my sessions' })).toHaveAttribute(
        'aria-checked',
        'true'
      )
    })
    await person.click(battery)
    await waitFor(() => {
      expect(screen.getByRole('switch', { name: 'Keep going on battery power' })).toHaveAttribute(
        'aria-checked',
        'true'
      )
    })
    await person.click(screen.getByRole('switch', { name: 'Describe my sessions' }))
    await waitFor(() => {
      expect(screen.getByRole('switch', { name: 'Describe my sessions' })).toHaveAttribute(
        'aria-checked',
        'false'
      )
    })
    expect(controls.descriptionConfigures).toEqual([
      { enabled: true, on_battery: null },
      { enabled: null, on_battery: true },
      { enabled: false, on_battery: null }
    ])
    // Turning them off left the battery setting as it was.
    expect(screen.getByRole('switch', { name: 'Keep going on battery power' })).toHaveAttribute(
      'aria-checked',
      'true'
    )
  })

  it('says why a host offers nothing, and offers no control for it', async () => {
    const { port, controls } = fakeHost()
    controls.changeDescriptionSetup({
      offered: false,
      profile_id: null,
      asset_bytes: '0',
      sources: [],
      unavailable: 'this processor lacks AVX2, which the description process needs'
    })
    open(port, { view: 'setup' })
    await toHostStep()
    const reason = await screen.findByTestId('setup-model-unavailable')
    expect(reason).toHaveTextContent('This host offers no model.')
    expect(reason).toHaveTextContent('this processor lacks AVX2')
    expect(screen.queryByTestId('setup-model-download')).toBeNull()
    expect(screen.queryByTestId('setup-model-size')).toBeNull()
    expect(screen.queryByRole('switch', { name: 'Describe my sessions' })).toBeNull()
    expect(screen.getByTestId('setup-model-status')).toHaveTextContent('Not offered here')
  })

  it('says a fetch failed and offers it again', async () => {
    const { port, controls } = fakeHost()
    controls.changeDescriptionSetup({ download: 'failed', failure: 'the connection was reset' })
    open(port, { view: 'setup' })
    await toHostStep()
    expect(await screen.findByTestId('setup-model-failure')).toHaveTextContent(
      'The download failed. the connection was reset'
    )
    expect(screen.getByTestId('setup-model-download')).toHaveTextContent('Try the download again')
  })

  it('shows a refused write in the host’s words and keeps what the host offers on the card', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    const refusing: HostPort = {
      ...port,
      descriptionDownload: () =>
        Promise.reject(
          Object.assign(new Error('this host has no model to fetch'), {
            code: 'RESOURCE_UNAVAILABLE'
          })
        )
    }
    open(refusing, { view: 'setup' })
    await toHostStep()
    await person.click(await screen.findByTestId('setup-model-download'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-model-refused')).toHaveTextContent(
        'this host has no model to fetch'
      )
    })
    expect(screen.getByTestId('setup-model-size')).toBeInTheDocument()
  })

  // A host reached as a paired device answers the card's read and refuses its two writes, which
  // only the host's own socket may make. The card names the host's refusal and shows the state as
  // the host holds it.
  it('names the host’s refusal of each write from a paired device and shows the state as it stands', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.reachAsPairedDevice()
    open(port, { view: 'setup' })
    await toHostStep()
    expect(await screen.findByTestId('setup-model-size')).toBeInTheDocument()

    await person.click(screen.getByRole('switch', { name: 'Describe my sessions' }))
    await waitFor(() => {
      expect(screen.getByTestId('setup-model-refused')).toHaveTextContent(
        'a setting is not changed from a paired device'
      )
    })
    expect(screen.getByRole('switch', { name: 'Describe my sessions' })).toHaveAttribute(
      'aria-checked',
      'false'
    )

    await person.click(screen.getByTestId('setup-model-download'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-model-refused')).toHaveTextContent(
        'the download is not changed from a paired device'
      )
    })
    expect(screen.getByTestId('setup-model-download')).toBeEnabled()
    expect(controls.descriptionConfigures).toEqual([])
    expect(controls.descriptionDownloads).toEqual([])
  })

  // Section 22: a description that is not being made is not implied by an "On" that says nothing
  // else. A host that has paused inference says why, in words.
  it('says why no description is being made while the host has paused inference, and says only On when it has not', async () => {
    const { port, controls } = fakeHost()
    controls.changeDescriptionSetup({
      download: 'verified',
      fetched_bytes: '1561318368',
      enabled: true,
      paused: 'battery'
    })
    open(port, { view: 'setup' })
    await toHostStep()
    expect(await screen.findByTestId('setup-model-status')).toHaveTextContent('On, paused')
    expect(screen.getByTestId('setup-model-paused')).toHaveTextContent('the host is on battery')

    act(() => {
      controls.changeDescriptionSetup({ paused: null, state: 'resident' })
    })
    await userEvent.click(screen.getByRole('switch', { name: 'Keep going on battery power' }))
    await waitFor(() => {
      expect(screen.getByTestId('setup-model-status')).toHaveTextContent(/^On$/)
    })
    expect(screen.queryByTestId('setup-model-paused')).toBeNull()
  })

  // A read the host has not answered does not hold the card's controls: a press goes to the host
  // whether or not an earlier read is still on its way.
  it('sends a press to the host while a read of the setup has not been answered', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.changeDescriptionSetup({ download: 'running', can_cancel: true, fetched_bytes: '100' })
    open(port, { view: 'setup' })
    await toHostStep()
    const cancel = await screen.findByTestId('setup-model-cancel')
    const held = controls.hold('descriptionSetup')
    await person.click(cancel)
    await waitFor(() => {
      expect(controls.descriptionDownloads).toHaveLength(1)
      expect(held.count).toBeGreaterThan(0)
    })
    await person.click(screen.getByTestId('setup-model-cancel'))
    await waitFor(() => {
      expect(controls.descriptionDownloads).toHaveLength(2)
    })
    held.release()
  })

  // The host's power, heat and memory change with no press: a pause that ends is shown within a few
  // seconds on a card left open, and not only when a control is pressed.
  it('shows that a pause has ended on a card left open while descriptions are on', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const { port, controls } = fakeHost()
    controls.changeDescriptionSetup({
      download: 'verified',
      fetched_bytes: '1561318368',
      enabled: true,
      paused: 'battery'
    })
    open(port, { view: 'setup' })
    await toHostStep()
    expect(await screen.findByTestId('setup-model-status')).toHaveTextContent('On, paused')

    controls.changeDescriptionSetup({ paused: null, state: 'resident' })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_000)
    })
    await waitFor(() => {
      expect(screen.getByTestId('setup-model-status')).toHaveTextContent(/^On$/)
    })
    expect(screen.queryByTestId('setup-model-paused')).toBeNull()
  })

  it('shows a host that refuses a device its setup in the host’s words', async () => {
    const { port, controls } = fakeHost()
    controls.setRights(['session.create'])
    open(port, { view: 'setup' })
    await toHostStep()
    expect(await screen.findByTestId('setup-model-unread')).toHaveTextContent(
      'This device may not manage this host.'
    )
  })

  // A fetch the host was running may still run when a read of it is refused, so the card keeps what
  // it last read, says that it is the last read, keeps the control that stops the fetch, and goes on
  // asking without a press until the host answers.
  it('keeps the control that stops a fetch, and says that the fetch may still run, while the host does not answer', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const { port, controls } = fakeHost()
    controls.changeDescriptionSetup({
      download: 'running',
      can_cancel: true,
      fetched_bytes: '780659184'
    })
    open(port, { view: 'setup' })
    await toHostStep()
    await screen.findByTestId('setup-model-cancel')
    expect(screen.queryByTestId('setup-model-lost')).toBeNull()

    act(() => {
      controls.setConnected(false)
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(PROGRESS_EVERY_MS)
    })
    await waitFor(() => {
      expect(screen.queryByTestId('setup-model-lost')).not.toBeNull()
    })
    expect(screen.getByTestId('setup-model-lost')).toHaveTextContent('cannot be contacted')
    expect(screen.getByTestId('setup-model-lost')).toHaveTextContent(
      'The download may still be running'
    )
    expect(screen.queryByTestId('setup-model-cancel')?.textContent).toBe('Cancel the download')
    expect(screen.queryByTestId('setup-model-retry')).toBeNull()
    expect(screen.queryByTestId('setup-model-unread')).toBeNull()
    expect(screen.queryByTestId('setup-model-status')?.textContent).toBe(
      'Downloading, not confirmed'
    )
    expect(screen.queryByTestId('setup-model-progress')?.textContent).toMatch(/^Last read/)

    // The card asks again by itself: the host answers, and no control was pressed.
    act(() => {
      controls.setConnected(true)
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(PROGRESS_EVERY_MS)
    })
    await waitFor(() => {
      expect(screen.queryByTestId('setup-model-lost')).toBeNull()
    })
    expect(screen.queryByTestId('setup-model-status')?.textContent).toBe('Downloading')
    expect(screen.queryByTestId('setup-model-progress')?.textContent).not.toMatch(/Last read/)
  })

  // The host may be gone when the press arrives: it is refused in the host's words and the control
  // stays, so a person whose connection dropped for a moment can stop the fetch when it is back.
  it('refuses a press on the control that stops the fetch in the host’s words while the host does not answer, and stops the fetch once it does', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const { port, controls } = fakeHost()
    controls.changeDescriptionSetup({
      download: 'running',
      can_cancel: true,
      fetched_bytes: '780659184'
    })
    open(port, { view: 'setup' })
    await toHostStep()
    await screen.findByTestId('setup-model-cancel')
    act(() => {
      controls.setConnected(false)
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(PROGRESS_EVERY_MS)
    })
    await waitFor(() => {
      expect(screen.queryByTestId('setup-model-lost')).not.toBeNull()
    })

    await userEvent.click(screen.getByTestId('setup-model-cancel'))
    await waitFor(() => {
      expect(screen.queryByTestId('setup-model-refused')?.textContent).toMatch(/cannot be contacted/)
    })
    expect(controls.descriptionDownloads).toEqual([])
    expect(screen.queryByTestId('setup-model-cancel')).not.toBeNull()

    act(() => {
      controls.setConnected(true)
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(PROGRESS_EVERY_MS)
    })
    await waitFor(() => {
      expect(screen.queryByTestId('setup-model-lost')).toBeNull()
    })
    await userEvent.click(screen.getByTestId('setup-model-cancel'))
    await waitFor(() => {
      expect(controls.descriptionDownloads).toEqual([{ action: 'cancel' }])
    })
    await waitFor(() => {
      expect(screen.queryByTestId('setup-model-status')?.textContent).toBe('Not downloaded')
    })
    expect(screen.queryByTestId('setup-model-refused')).toBeNull()
  })

  it('says the offer could not be read when the host cannot be reached, and asks again on request', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.setConnected(false)
    open(port, { view: 'setup' })
    await toHostStep()
    expect(await screen.findByTestId('setup-model-unread')).toHaveTextContent(
      'What this host offers could not be read.'
    )
    expect(screen.queryByTestId('setup-model-size')).toBeNull()
    act(() => {
      controls.setConnected(true)
    })
    await person.click(screen.getByTestId('setup-model-retry'))
    expect(await screen.findByTestId('setup-model-size')).toBeInTheDocument()
  })
})
