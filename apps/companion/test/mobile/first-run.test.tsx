/**
 * A phone's first launch: with no host paired it shows only pairing, then the value to compare,
 * then one question about notifications, and then the application.
 *
 * The scripted host stands in for native code: it publishes the states native code would, and a
 * test changes them the way an attempt would. A stand-in element is the application, so that what
 * these cases hold the root to is when the application shows, not what is in it.
 */

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type {
  AttemptState,
  FailureKind,
  HostRow,
  PairingFailure,
  PairingView,
  PushView
} from '../../src/host/port'
import { Shell } from '../../src/mobile/entry'
import { FirstRun } from '../../src/mobile/first-run/FirstRun'
import { shownFailure } from '../../src/mobile/first-run/words'
import {
  actionLabel,
  failureSentence,
  failureWords,
  SETUP_GUIDE_ADDRESS,
  STOP_LATE_MS,
  STOP_LATE_WORDS,
  STOPPING_WORDS
} from '../../src/pairing/words'

afterEach(() => {
  cleanup()
  vi.useRealTimers()
  window.history.pushState({}, '', '/')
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
/** What the value's page asks of the person: type the value at the computer, and approve only where another phone shows it. */
const TYPE_THE_VALUE =
  'Your computer is asking for the verification value now. If another phone is already paired, approve this phone there only if it shows the same value.'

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
      <FirstRun surface="ios">
        <div data-testid="the-application">The application</div>
      </FirstRun>
    </AppProvider>
  )
  return { controls }
}

/** What an element draws for the eye, as one line: the words that are only said aloud are left out. */
function written(element: Element): string {
  const copy = element.cloneNode(true) as Element
  for (const said of Array.from(copy.querySelectorAll('.spoken-form'))) said.remove()
  return (copy.textContent ?? '').replace(/\s+/g, ' ').trim()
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

  it('says in three steps how KalaReach gets onto the computer, and that a command is typed in a terminal', async () => {
    start()
    await waitFor(() => {
      expect(screen.queryByRole('heading', { name: 'Pair your computer' })).not.toBeNull()
    })
    const lead = screen.getByText('KalaReach runs on your computer. This phone pairs with it.')
    const list = screen.getByTestId('install-steps')
    expect(list.tagName).toBe('OL')
    const steps = within(list).getAllByRole('listitem')
    expect(steps.map((step) => Array.from(step.children).map(written))).toEqual([
      ['Open a terminal on your computer', 'On a Mac, open the Terminal app.'],
      [
        'Install KalaReach',
        'On the computer, go to reach.kala.to/tester and paste its install command into the terminal.'
      ],
      [
        'Get a pairing code',
        'Setup starts by itself. At its step “Pair your phone”, press Enter, and a code appears.'
      ]
    ])

    // The address stands once, in the second step, as text to select and read as an address, not as a link.
    const address = screen.getByTestId('setup-guide-address')
    expect(address.textContent).toBe(SETUP_GUIDE_ADDRESS)
    expect(SETUP_GUIDE_ADDRESS).toBe('reach.kala.to/tester')
    expect(steps[1]).toContainElement(address)
    expect(within(steps[1]).getByText('reach dot kala dot to slash tester')).toBeInTheDocument()
    expect(address).toHaveAttribute('aria-hidden', 'true')
    expect(screen.queryByRole('link')).toBeNull()

    const code = screen.getByText('kr pair')
    expect(code.tagName).toBe('CODE')
    const quiet = code.closest('p')
    expect(quiet).not.toBeNull()
    expect(written(quiet as HTMLElement)).toBe(
      'KalaReach is already on your computer? Run kr pair in a terminal to get a code.'
    )

    // The text comes first, in this order, and the two controls stand after it.
    const scan = screen.getByRole('button', { name: 'Scan code' })
    const enter = screen.getByRole('button', { name: 'Enter code' })
    const follows = (before: Element, after: Element): boolean =>
      (before.compareDocumentPosition(after) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0
    expect(follows(lead, list)).toBe(true)
    expect(follows(list, quiet as HTMLElement)).toBe(true)
    expect(follows(quiet as HTMLElement, scan)).toBe(true)
    expect(follows(scan, enter)).toBe(true)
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
    expect(screen.getByRole('button', { name: 'Paste code' })).toBeInTheDocument()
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

  it('puts the voice routes behind the first launch on a phone with no host paired', async () => {
    for (const search of ['?tab=voice', '?view=voice']) {
      window.history.pushState({}, '', `/${search}`)
      const { port } = fakeHost()
      render(
        <AppProvider port={port}>
          <Shell surface="ios" />
        </AppProvider>
      )
      await waitFor(() => {
        expect(screen.queryByRole('heading', { name: 'Pair your computer' })).not.toBeNull()
      })
      cleanup()
    }
  })

  it('gives the first launch the phone surface, so a control is as tall as the platform asks', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <Shell surface="android" />
      </AppProvider>
    )
    await screen.findByRole('heading', { name: 'Pair your computer' })
    expect(document.documentElement.dataset.surface).toBe('android')
  })
})

describe('the value to compare', () => {
  it('shows the value, large, while the host is asked, and nothing is paired yet', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: AWAITING })
    expect(await screen.findByRole('heading', { name: 'Type this value on your computer' })).toBeInTheDocument()
    const value = screen.queryByTestId('verification-value')
    expect(value).not.toBeNull()
    expect(value?.textContent).toContain('f3c1')
    expect(value?.textContent).toContain('46fd')
    expect(screen.getByText(TYPE_THE_VALUE)).toBeInTheDocument()
    expect(screen.getByTestId('grant-line')).toHaveTextContent(
      'If approved, this phone can answer questions.'
    )
    expect(screen.getByTestId('waiting-line')).toHaveTextContent('Waiting for your computer')
    expect(screen.queryByText(/Paired with/)).toBeNull()
    expect(screen.queryByTestId('the-application')).toBeNull()
  })

  it('asks the person to type the value, and to approve only where an owner device shows it', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: AWAITING })
    await screen.findByRole('heading', { name: 'Type this value on your computer' })
    expect(screen.queryByText(TYPE_THE_VALUE)).not.toBeNull()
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

  it('shows no value before the host is asked', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    expect(screen.queryByTestId('verification-value')).toBeNull()
    for (const stage of ['reaching_service', 'checking_code', 'reaching_host'] as const) {
      attempt(controls, { state: { state: 'working', stage } })
      expect(await screen.findByRole('heading', { name: 'Pairing' })).toBeInTheDocument()
      expect(screen.queryByTestId('verification-value')).toBeNull()
    }
    attempt(controls, { state: { state: 'reconnecting', value: null, expires_at_ms: IN_FIVE_MINUTES } })
    expect(await screen.findByRole('heading', { name: 'Reaching your computer' })).toBeInTheDocument()
    expect(screen.queryByTestId('verification-value')).toBeNull()
  })

  it('puts the value directly after the title, and makes the waiting line no live region', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: AWAITING })
    const title = await screen.findByRole('heading', { name: 'Type this value on your computer' })
    expect(title.nextElementSibling).toBe(screen.getByTestId('verification-value').parentElement)
    expect(screen.getByTestId('waiting-line')).not.toHaveAttribute('role')
  })

  it('says that the host keeps the request when the wait is stopped', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: AWAITING })
    await userEvent.click(await screen.findByTestId('stop-waiting'))
    const words = await screen.findAllByText(/Your computer keeps the request until it expires/)
    expect(words.some((each) => each.closest('.toast') !== null)).toBe(true)
  })

  it('says why a stop failed', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: AWAITING })
    const held = controls.holdStop()
    await userEvent.click(await screen.findByTestId('stop-waiting'))
    act(() => {
      held.refuse('The stop could not be sent.')
    })
    const words = await screen.findAllByText(/The stop could not be sent/)
    expect(words.some((each) => each.closest('.toast') !== null)).toBe(true)
    expect(screen.getByRole('heading', { name: 'Type this value on your computer' })).toBeInTheDocument()
  })

  it('says on the stop line what a stop is doing, and after ten seconds that it is not confirmed', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: AWAITING })
    const stop = await screen.findByTestId('stop-waiting')
    const held = controls.holdStop()
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    try {
      fireEvent.click(stop)
      const line = screen.getByTestId('stop-line')
      expect(stop).toHaveAttribute('aria-describedby', line.id)
      expect(line).toHaveTextContent(STOPPING_WORDS)
      act(() => {
        vi.advanceTimersByTime(STOP_LATE_MS)
      })
      expect(line).toHaveTextContent(STOP_LATE_WORDS)
    } finally {
      vi.useRealTimers()
    }
    await act(async () => {
      held.answer()
      await Promise.resolve()
    })
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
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
    await screen.findByRole('heading', { name: 'Type this value on your computer' })
    expect(screen.queryByText(/Paired with/)).toBeNull()
    attempt(controls, { state: PAIRED, hosts: [STUDIO] })
    expect(await screen.findByRole('heading', { name: 'Paired with studio' })).toBeInTheDocument()
    expect(screen.getByTestId('paired-line')).toHaveTextContent(
      'This phone can answer questions on studio.'
    )
    expect(screen.queryByTestId('the-application')).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: 'Set up notifications' }))
    expect(
      await screen.findByRole('heading', { name: 'Tell me when an agent needs me' })
    ).toBeInTheDocument()
    expect(controls.stops.count).toBe(1)
    expect(screen.queryByTestId('the-application')).toBeNull()
  })

  it('holds the application back between Paired and the answer', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: PAIRED, hosts: [STUDIO] })
    await act(async () => {
      await Promise.resolve()
    })
    expect(screen.queryByTestId('the-application')).toBeNull()
    expect(await screen.findByRole('heading', { name: 'Paired with studio' })).toBeInTheDocument()
    const held = controls.holdStop()
    await userEvent.click(screen.getByRole('button', { name: 'Set up notifications' }))
    // Native code publishes the first screen again before the stop has answered.
    attempt(controls, { state: { state: 'idle' } })
    expect(screen.queryByRole('heading', { name: 'Pair your computer' })).toBeNull()
    expect(screen.queryByTestId('the-application')).toBeNull()
    expect(screen.getByRole('heading', { name: 'Paired with studio' })).toBeInTheDocument()
    await act(async () => {
      held.answer()
      await Promise.resolve()
    })
    expect(
      await screen.findByRole('heading', { name: 'Tell me when an agent needs me' })
    ).toBeInTheDocument()
    expect(screen.queryByTestId('the-application')).toBeNull()
  })

  it('asks for one stop however often Continue is pressed', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: PAIRED, hosts: [STUDIO] })
    const held = controls.holdStop()
    const done = await screen.findByRole('button', { name: 'Set up notifications' })
    await userEvent.click(done)
    await userEvent.click(done)
    await userEvent.click(done)
    expect(controls.stops.count).toBe(1)
    expect(screen.queryByRole('heading', { name: 'Tell me when an agent needs me' })).toBeNull()
    await act(async () => {
      held.answer()
      await Promise.resolve()
    })
    expect(
      await screen.findByRole('heading', { name: 'Tell me when an agent needs me' })
    ).toBeInTheDocument()
    expect(controls.stops.count).toBe(1)
  })

  it('keeps the explanation of Continue until the stop answers', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: PAIRED, hosts: [STUDIO] })
    const done = await screen.findByRole('button', { name: 'Set up notifications' })
    const held = controls.holdStop()
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    try {
      fireEvent.click(done)
      // Native code publishes the first screen again before the stop has answered.
      attempt(controls, { state: { state: 'idle' } })
      // The first check is a plain comparison of the line's text: a page that has lost the
      // explanation fails here, before any find or any matcher of the DOM library.
      expect(screen.queryByTestId('stop-line')?.textContent).toBe(STOPPING_WORDS)
      const line = screen.getByTestId('stop-line')
      expect(line).toHaveTextContent(STOPPING_WORDS)
      expect(screen.getByRole('button', { name: 'Set up notifications' })).toHaveAttribute('aria-describedby', line.id)
      act(() => {
        vi.advanceTimersByTime(STOP_LATE_MS)
      })
      expect(line).toHaveTextContent(STOP_LATE_WORDS)
    } finally {
      vi.useRealTimers()
    }
    await act(async () => {
      held.answer()
      await Promise.resolve()
    })
    expect(
      await screen.findByRole('heading', { name: 'Tell me when an agent needs me' })
    ).toBeInTheDocument()
  })

  it('drops the held Paired page when its host has left the list', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: PAIRED, hosts: [STUDIO] })
    expect(await screen.findByRole('heading', { name: 'Paired with studio' })).toBeInTheDocument()
    attempt(controls, { state: { state: 'idle' }, hosts: [] })
    expect(screen.queryByRole('heading', { name: 'Paired with studio' })).toBeNull()
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
    expect(screen.queryByTestId('the-application')).toBeNull()
  })

  it('goes back to the first screen when Continue ends a Paired page whose host left the list', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: PAIRED, hosts: [STUDIO] })
    await screen.findByRole('button', { name: 'Set up notifications' })
    // The host leaves the list while native code still says paired: the page stays until Continue.
    attempt(controls, { hosts: [] })
    const held = controls.holdStop()
    fireEvent.click(screen.getByRole('button', { name: 'Set up notifications' }))
    await act(async () => {
      held.answer()
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(screen.queryByRole('heading', { name: 'Pair your computer' })).not.toBeNull()
    })
    expect(screen.queryByRole('heading', { name: 'Tell me when an agent needs me' })).toBeNull()
    expect(screen.queryByTestId('the-application')).toBeNull()
  })

  it('goes on to the question when a host is held and the screen is back at its entry', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { hosts: [STUDIO] })
    expect(
      await screen.findByRole('heading', { name: 'Tell me when an agent needs me' })
    ).toBeInTheDocument()
    expect(screen.queryByTestId('the-application')).toBeNull()
  })

  it('starts the walk over when the host is forgotten while the question is open', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: PAIRED, hosts: [STUDIO] })
    await userEvent.click(await screen.findByRole('button', { name: 'Set up notifications' }))
    await screen.findByRole('heading', { name: 'Tell me when an agent needs me' })
    attempt(controls, { state: { state: 'idle' }, hosts: [] })
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: PAIRED, hosts: [STUDIO] })
    expect(await screen.findByRole('heading', { name: 'Paired with studio' })).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: 'Tell me when an agent needs me' })).toBeNull()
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
    await userEvent.click(await screen.findByRole('button', { name: 'Set up notifications' }))
    await screen.findByRole('heading', { name: 'Tell me when an agent needs me' })
    // The question takes a press once it has stood still; a case that answers it waits for that.
    await waitFor(() => {
      expect(screen.getByRole('main')).toHaveAttribute('data-settled', 'true')
    })
    return controls
  }

  /** The place of Continue and of the question's controls on a phone, which the stand-in page lacks. */
  const AT = { clientX: 195, clientY: 782 }
  function place(...controls: HTMLElement[]): void {
    for (const control of controls) {
      vi.spyOn(control, 'getBoundingClientRect').mockReturnValue({
        left: 24,
        top: 760,
        right: 366,
        bottom: 804,
        width: 342,
        height: 44,
        x: 24,
        y: 760,
        toJSON: () => ({})
      })
    }
  }

  /** The press of a pointer at the place of Continue. */
  function pressAt(control: HTMLElement): void {
    fireEvent.pointerDown(control, { ...AT, button: 0, pointerId: 1 })
  }

  /** Its release, and the click that follows it. */
  function releaseAt(control: HTMLElement): void {
    fireEvent.pointerUp(control, { ...AT, button: 0, pointerId: 1 })
    fireEvent.click(control, { ...AT, detail: 1 })
  }

  /** A complete tap at the place of Continue. */
  function tapAt(control: HTMLElement): void {
    pressAt(control)
    releaseAt(control)
  }

  /** Pairs against a held stop and taps Continue completely, so that the answer is still to come. */
  async function tappedContinue(): Promise<{
    controls: FakeHostControls
    held: ReturnType<FakeHostControls['holdStop']>
  }> {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: PAIRED, hosts: [STUDIO] })
    const done = await screen.findByRole('button', { name: 'Set up notifications' })
    const held = controls.holdStop()
    place(done)
    tapAt(done)
    return { controls, held }
  }

  /**
   * Taps Continue, then takes the clock in hand (timers and `performance`, the clock the control
   * reads) and lets the stop answer, so that the question shows at time 0 of that clock. The case
   * moves the clock by hand and restores it in `finally`; nothing under it waits or finds.
   */
  async function askedOnAClock(): Promise<FakeHostControls> {
    const { controls, held } = await tappedContinue()
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] })
    await act(async () => {
      held.answer()
      await vi.advanceTimersByTimeAsync(0)
    })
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
    expect(
      await screen.findByText('Notifications are off for KalaReach. Turn them on in Settings.')
    ).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Open Settings' })).toBeInTheDocument()
    expect(screen.queryByTestId('the-application')).toBeNull()
  })

  it('does not count a press that began before the notifications screen showed', async () => {
    const { controls, held } = await tappedContinue()
    // The answer comes between two complete taps at the place of Continue.
    await act(async () => {
      held.answer()
      await Promise.resolve()
    })
    const later = screen.getByRole('button', { name: 'Not now' })
    const turnOn = screen.getByRole('button', { name: 'Turn on notifications' })
    place(later, turnOn)
    tapAt(later)
    expect(screen.queryByTestId('the-application')).toBeNull()
    tapAt(turnOn)
    expect(controls.pushEnabled).toEqual([])
    expect(screen.getByRole('heading', { name: 'Tell me when an agent needs me' })).toBeInTheDocument()
    // Once the question has stood still, a tap answers it.
    await waitFor(() => {
      expect(screen.getByRole('main')).toHaveAttribute('data-settled', 'true')
    })
    tapAt(later)
    expect(screen.queryByTestId('the-application')).not.toBeNull()
  })

  it('does not take a press that began before the question settled', async () => {
    const { controls, held } = await tappedContinue()
    await act(async () => {
      held.answer()
      await Promise.resolve()
    })
    const later = screen.getByRole('button', { name: 'Not now' })
    place(later)
    // The press begins at once and is let go after the question has settled.
    pressAt(later)
    await waitFor(() => {
      expect(screen.getByRole('main')).toHaveAttribute('data-settled', 'true')
    })
    releaseAt(later)
    expect(screen.queryByTestId('the-application')).toBeNull()
    expect(controls.pushEnabled).toEqual([])
    // A press that begins after it has settled counts.
    tapAt(later)
    expect(screen.queryByTestId('the-application')).not.toBeNull()
  })

  it('takes a press on Not now only once the question has stood still for half a second', async () => {
    try {
      await askedOnAClock()
      const later = screen.getByRole('button', { name: 'Not now' })
      place(later)
      // A complete tap that begins 300 ms, then 499 ms, after the question showed answers nothing;
      // one at 500 ms answers.
      act(() => {
        vi.advanceTimersByTime(300)
      })
      tapAt(later)
      expect(screen.queryByTestId('the-application')).toBeNull()
      act(() => {
        vi.advanceTimersByTime(199)
      })
      tapAt(later)
      expect(screen.queryByTestId('the-application')).toBeNull()
      act(() => {
        vi.advanceTimersByTime(1)
      })
      tapAt(later)
      expect(screen.queryByTestId('the-application')).not.toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })

  it('takes a press on Turn on notifications only once the question has stood still', async () => {
    try {
      const controls = await askedOnAClock()
      const turnOn = screen.getByRole<HTMLButtonElement>('button', { name: 'Turn on notifications' })
      // The control waits for where notifications stand; the clock does not move while it does.
      for (let turns = 0; turns < 10 && turnOn.disabled; turns += 1) {
        await act(async () => {
          await vi.advanceTimersByTimeAsync(0)
        })
      }
      expect(turnOn.disabled).toBe(false)
      place(turnOn)
      tapAt(turnOn)
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0)
      })
      expect(controls.pushEnabled).toEqual([])
      act(() => {
        vi.advanceTimersByTime(500)
      })
      tapAt(turnOn)
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0)
      })
      expect(controls.pushEnabled).toEqual(['studio-reference'])
    } finally {
      vi.useRealTimers()
    }
  })

  it('looks again at where notifications stand when the person comes back from the settings', async () => {
    const controls = await pairedAndAsked()
    const before = controls.pushLooks.count
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await waitFor(() => {
      expect(controls.pushLooks.count).toBeGreaterThan(before)
    })
  })

  it("keeps native code's words for a registration nobody knows the outcome of, and offers to turn notifications on again", async () => {
    const controls = await pairedAndAsked()
    const words =
      'The host may or may not have taken this phone as a destination: the connection ended after the request was sent.'
    act(() => {
      controls.setPush({
        available: true,
        hosts: [
          {
            reference: 'studio-reference',
            state: 'needs_attention',
            words,
            settings: false,
            previews: true,
            unknown: { action_id: '6f1c2a40-8a1e-4b6d-9d57-0c4f3a6e1b11' }
          }
        ]
      })
    })
    expect(await screen.findByText(words)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Try again' })).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: 'Turn on notifications again' }))
    expect(controls.pushEnabledAfter).toEqual(['6f1c2a40-8a1e-4b6d-9d57-0c4f3a6e1b11'])
  })

  it('has no question to ask when notifications are already on for the host', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    act(() => {
      controls.setPush(NOTIFICATIONS_ON)
    })
    attempt(controls, { state: PAIRED, hosts: [STUDIO] })
    await userEvent.click(await screen.findByRole('button', { name: 'Set up notifications' }))
    expect(await screen.findByTestId('the-application')).toBeInTheDocument()
  })
})

describe('a refusal', () => {
  it('gives an expired code one short sentence and the long one behind Details', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    const failure = { kind: 'expired', tries_left: null } as const
    attempt(controls, { state: { state: 'ended', failure, mode: 'code', service: null } })
    expect(await screen.findByTestId('failure-short')).toHaveTextContent('The code has expired.')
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
      'The camera is off for KalaReach. Turn it on in Settings, or type the code.'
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
    await userEvent.click(screen.getByRole('button', { name: 'Try again' }))
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
    expect(controls.stops.count).toBe(1)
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
      'KalaReach is busy. Try again in about 30 seconds.'
    )
  })

  it('says, for every kind of failure, the fact that its long sentence carries', () => {
    // Each kind has its own words: what must be said, and what must not be. A short sentence that
    // loses the fact, or says the opposite, fails here by the kind's own entry.
    const FACTS: Record<FailureKind, { readonly says: RegExp; readonly not?: RegExp }> = {
      malformed: { says: /ten characters/ },
      device_tries_used: { says: /tried five times/ },
      service_unreachable: { says: /KalaReach could not connect/, not: /your computer/ },
      service_not_pairing: { says: /cannot pair a computer/ },
      no_host_answered: { says: /No computer answered for this code.*A code lasts five minutes/ },
      not_authenticated: { says: /code did not work/ },
      host_tries_used: { says: /Too many wrong codes/ },
      expired: { says: /has expired/ },
      timed_out: { says: /did not finish in time/, not: /expired/ },
      did_not_finish: { says: /Pairing did not finish/ },
      declined: { says: /owner declined this phone/, not: /computer declined/ },
      withdrawn: { says: /code was withdrawn/ },
      host_restarted: { says: /computer restarted before pairing finished/ },
      another_device_waiting: { says: /Another device is already waiting for approval/ },
      host_unreachable: { says: /Could not reach your computer/ },
      relay_capacity: { says: /KalaReach is busy\. Try again in about 2 minutes/ },
      relay_fault: { says: /not working right now\. Try again in about 2 minutes/, not: /busy/ },
      release_skew: { says: /cannot pair right now\. Update the app/, not: /Try again/ },
      host_mismatch: { says: /did not match your computer, so pairing stopped/ },
      already_paired: { says: /already paired with this computer/ },
      not_an_invitation: { says: /not a KalaReach code/ },
      newer_invitation: { says: /needs a newer version of KalaReach/, not: /Try again/ },
      nothing_to_paste: { says: /clipboard has no code/ },
      camera_denied: { says: /camera is off for KalaReach\. Turn it on in Settings/ },
      no_code_found: { says: /No KalaReach code was found in that picture/ },
      reader_failed: { says: /camera could not be started/ },
      store_failed: { says: /could not save the pairing on this phone.*Nothing was sent/ },
      approval_unknown: {
        says: /may have approved this phone.*cannot tell\. Ask the owner to check on the computer/
      },
      pairing_removed: {
        says: /removed from this phone before it finished, so this phone is not paired/,
        not: /this computer/
      },
      newer_pairing_started: {
        says: /Another pairing started on this phone first.*was not saved/,
        not: /this computer/
      },
      paired_again: {
        says: /This phone was paired again.*newer pairing is in use/,
        not: /this computer/
      }
    }
    const kinds = Object.keys(FACTS) as FailureKind[]
    expect(kinds).toHaveLength(31)
    for (const kind of kinds) {
      const failure: PairingFailure =
        kind === 'relay_capacity' || kind === 'relay_fault'
          ? { kind, tries_left: null, retry_after_seconds: 90 }
          : { kind, tries_left: null }
      const shown = shownFailure(failure, 'reach.kala.to', 'code', 'camera')
      const fact = FACTS[kind]
      expect(shown.sentence, `${kind} says its fact`).toMatch(fact.says)
      if (fact.not !== undefined) expect(shown.sentence, `${kind} does not say the opposite`).not.toMatch(fact.not)
      // Where the short sentence says less than the long one, the long one stands behind Details.
      if (shown.long !== null) expect(shown.long, `${kind} keeps its long sentence`).toBe(failureSentence(failure, 'reach.kala.to', 'code', 'camera'))
    }
    // Only an update helps after these two, so neither offers another try.
    for (const kind of ['release_skew', 'newer_invitation'] as const) {
      const shown = shownFailure({ kind, tries_left: null }, 'reach.kala.to', 'code', 'camera')
      expect(actionLabel(shown.action, 'camera'), `${kind} offers no new try`).toBe('Close')
    }
    // A failure after which the invitation can no longer be used says so.
    for (const kind of ['host_unreachable', 'relay_capacity', 'relay_fault', 'release_skew'] as const) {
      const spent: PairingFailure =
        kind === 'host_unreachable' || kind === 'release_skew'
          ? { kind, tries_left: null, invitation_spent: true }
          : { kind, tries_left: null, retry_after_seconds: 90, invitation_spent: true }
      const sentence = shownFailure(spent, 'reach.kala.to', 'code', 'camera').sentence
      expect(sentence, `${kind} says it is spent`).toMatch(/can no longer be used/)
      // A new try before the service's wait is over fails the same way, so both forms say the wait.
      if (kind === 'relay_capacity' || kind === 'relay_fault') {
        expect(sentence, `${kind} says its wait when it is spent`).toMatch(/in about 2 minutes/)
      }
    }
  })

  it('opens the service form on an unpaired phone when the service does not offer pairing', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, {
      state: {
        state: 'ended',
        failure: { kind: 'service_not_pairing', tries_left: null },
        mode: 'code',
        service: 'reach.kala.to'
      }
    })
    await userEvent.click(await screen.findByRole('button', { name: 'Change service' }))
    const field = await screen.findByLabelText('Pairing service')
    await userEvent.clear(field)
    await userEvent.type(field, 'https://pair.example.org')
    await userEvent.click(screen.getByRole('button', { name: 'Use this service' }))
    const words = await screen.findAllByText('Codes now go through pair.example.org.')
    expect(words.some((each) => each.closest('.toast') !== null)).toBe(true)
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
    expect(screen.queryByLabelText('Pairing service')).toBeNull()
  })
})

describe('the screens', () => {
  it('moves focus to the heading of the first screen when it comes back after an attempt', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    expect(document.activeElement).toBe(document.body)
    attempt(controls, { state: AWAITING })
    await userEvent.click(await screen.findByTestId('stop-waiting'))
    const heading = await screen.findByRole('heading', { name: 'Pair your computer' })
    await waitFor(() => {
      expect(document.activeElement).toBe(heading)
    })
  })

  it('puts focus on the code field, not the heading, for an entry that is not the first view after an attempt', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, { state: AWAITING })
    await userEvent.click(await screen.findByTestId('stop-waiting'))
    const heading = await screen.findByRole('heading', { name: 'Pair your computer' })
    await waitFor(() => {
      expect(document.activeElement).toBe(heading)
    })
    await userEvent.click(screen.getByRole('button', { name: 'Enter code' }))
    const field = await screen.findByLabelText('Pairing code')
    await waitFor(() => {
      expect(document.activeElement).toBe(field)
    })
  })

  it('resets the scroll position at each new screen', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    const root = document.scrollingElement ?? document.documentElement
    root.scrollTop = 240
    attempt(controls, { state: AWAITING })
    await screen.findByRole('heading', { name: 'Type this value on your computer' })
    expect(root.scrollTop).toBe(0)
  })

  it('cancels a pasted invitation with Escape anywhere on its page', async () => {
    const { controls } = start()
    await screen.findByRole('heading', { name: 'Pair your computer' })
    attempt(controls, {
      invitation: {
        mode: 'code',
        origin_host: 'reach.kala.to',
        names_another_origin: false,
        rights: null,
        authority: null,
        grant_expires_at_ms: null,
        expires_at_ms: null
      }
    })
    const heading = await screen.findByRole('heading', { name: 'Pair with this code?' })
    await waitFor(() => {
      expect(document.activeElement).toBe(heading)
    })
    await userEvent.keyboard('{Escape}')
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
    expect(controls.stops.count).toBe(1)
  })
})
