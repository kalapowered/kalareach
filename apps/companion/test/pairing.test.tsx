/**
 * The pairing screen and the owner's confirmations, driven the way a person drives them.
 *
 * The scripted host stands in for native code: it publishes the states native code would, and a
 * test changes them the way an attempt would. What the page draws is what the person sees.
 */

import { describe, expect, it, vi } from 'vitest'
import { act, fireEvent, isInaccessible, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { App } from '../src/App'
import { AppProvider, type Place } from '../src/app/state'
import { fakeHost, type FakeHostControls } from '../src/host/fake'
import type { AttemptState, ConfirmationRequest, PairingFailure, WaitlessKind } from '../src/host/port'
import { failureWords } from '../src/pairing/words'
import { heardIn, readAloud, regionsOf, shown } from './live-regions'

function start(initialPlace: Place = { view: 'pairing' }): { controls: FakeHostControls } {
  const { port, controls } = fakeHost()
  render(
    <AppProvider port={port} initialPlace={initialPlace}>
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

const IN_FIVE_MINUTES = Date.now() + 5 * 60_000

/** A code attempt through the configured service that ended as `kind`. */
function ended(kind: WaitlessKind, tries_left: number | null): AttemptState {
  return { state: 'ended', failure: { kind, tries_left }, mode: 'code', service: null }
}

/** A code attempt through the configured service that the managed relay could not take. */
function turnedAway(tries_left: number | null, retry_after_seconds: number): AttemptState {
  const failure: PairingFailure = { kind: 'relay_capacity', tries_left, retry_after_seconds }
  return { state: 'ended', failure, mode: 'code', service: null }
}

describe('pairing with a host', () => {
  // KR-REQ-10.11: the code field turns off autocapitalisation and autocorrection, and takes the code
  // with its case exactly as typed.
  it('starts at the code field, focused, and takes a code exactly as typed', async () => {
    start()
    expect(await screen.findByRole('heading', { name: 'Pair with a host' })).toBeInTheDocument()
    const field = screen.getByLabelText('Pairing code')
    await waitFor(() => {
      expect(document.activeElement).toBe(field)
    })
    expect(field.getAttribute('autocapitalize')).toBe('off')
    expect(field.getAttribute('autocorrect')).toBe('off')
    expect(field.getAttribute('spellcheck')).toBe('false')
    expect(field.getAttribute('enterkeyhint')).toBe('go')
    expect(field.getAttribute('placeholder')).toBe('XXXX-XXX-XXX')
    await userEvent.type(field, 'aB3x-Yz7-9Qw')
    expect((field as HTMLInputElement).value).toBe('aB3x-Yz7-9Qw')
  })

  it('enables Pair at ten valid characters and sends the code to native code once', async () => {
    const { controls } = start()
    const field = await screen.findByLabelText('Pairing code')
    const pair = screen.getByTestId('pair')
    await userEvent.type(field, 'aB3x-Yz7-9Q')
    expect(pair).toBeDisabled()
    await userEvent.type(field, 'w')
    expect(pair).toBeEnabled()
    await userEvent.type(field, '{Enter}')
    expect(controls.startedCodes).toEqual(['aB3x-Yz7-9Qw'])
  })

  it('says inline what is wrong with a character, but not while an input method composes', async () => {
    start()
    const field = await screen.findByLabelText('Pairing code')
    fireEvent.compositionStart(field)
    fireEvent.change(field, { target: { value: 'aB0' } })
    expect(screen.queryByRole('alert')).toBeNull()
    fireEvent.compositionEnd(field)
    expect((await screen.findByRole('alert')).textContent).toMatch(/never contains “0”/)
  })

  it('shows one status line while working, and the value with its grant once the host asks', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, { state: 'working', stage: 'checking_code' })
    expect((await screen.findByTestId('pairing-status')).textContent).toMatch('Checking the code')
    attempt(controls, {
      state: 'awaiting_approval',
      value: 'f3c1 46fd',
      expires_at_ms: IN_FIVE_MINUTES,
      rights: ['session.view'],
      authority: 'view sessions',
      grant_expires_at_ms: null
    })
    const heading = await screen.findByRole('heading', { name: 'Check this value on the host' })
    await waitFor(() => {
      expect(document.activeElement).toBe(heading)
    })
    const value = screen.getByTestId('verification-value')
    expect(value.textContent).toContain('f 3 c 1, 4 6 f d')
    expect(within(value).getAllByText(/^(f3c1|46fd)$/)).toHaveLength(2)
    expect(screen.getByTestId('grant-line').textContent).toBe(
      'If approved, this computer can view sessions.'
    )
    expect(screen.getByTestId('waiting-line').textContent).toMatch(/Waiting for approval, [45] minutes left/)
  })

  it('keeps the value on screen while reconnecting, and shows none before the host confirmed it', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, { state: 'reconnecting', value: null, expires_at_ms: null })
    expect((await screen.findByTestId('pairing-status')).textContent).toBe(
      'Connection lost. Reconnecting.'
    )
    expect(screen.queryByTestId('verification-value')).toBeNull()
    attempt(controls, { state: 'reconnecting', value: 'f3c1 46fd', expires_at_ms: null })
    expect(await screen.findByTestId('verification-value')).toBeInTheDocument()
  })

  it('stops waiting on this computer only, and says the host keeps the request', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, {
      state: 'awaiting_approval',
      value: 'f3c1 46fd',
      expires_at_ms: IN_FIVE_MINUTES,
      rights: [],
      authority: 'view sessions',
      grant_expires_at_ms: null
    })
    await userEvent.click(await screen.findByTestId('stop-waiting'))
    expect(
      await screen.findByText(
        'Stopped. The host keeps the request until it expires or the owner declines it.'
      )
    ).toBeInTheDocument()
    expect(await screen.findByRole('heading', { name: 'Pair with a host' })).toBeInTheDocument()
  })

  it('says what this computer became once paired', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, {
      state: 'paired',
      host: { name: 'r on macos', owner: true, authority: 'manage the host as an owner', grant_expires_at_ms: null }
    })
    expect(await screen.findByRole('heading', { name: 'Paired with r on macos' })).toBeInTheDocument()
    expect(screen.getByTestId('paired-line').textContent).toBe(
      'This computer is an owner of r on macos. It will ask you to confirm changes there.'
    )
  })

  it('gives every failure kind its own sentence and action, with the tries line when charged', async () => {
    const kinds: WaitlessKind[] = [
      'service_unreachable',
      'service_not_pairing',
      'no_host_answered',
      'not_authenticated',
      'timed_out',
      'approval_unknown'
    ]
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    for (const kind of kinds) {
      attempt(controls, ended(kind, 3))
      const sentence = await screen.findByTestId('failure-sentence')
      expect(shown(sentence)).toBe(
        `${failureWords({ kind }, 'reach.kala.to').sentence} 3 tries left on this device.`
      )
      // The alert says the service as words, wherever its sentence names it.
      expect(readAloud(sentence)).toBe(
        `${failureWords({ kind }, 'reach dot kala dot to').sentence} 3 tries left on this device.`
      )
    }
    attempt(controls, ended('declined', null))
    expect((await screen.findByTestId('failure-sentence')).textContent).toBe(
      'The owner declined this device on the host.'
    )
  })

  it('says that the pairing was removed before it finished, in the ruled words', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, ended('pairing_removed', null))
    expect((await screen.findByTestId('failure-sentence')).textContent).toBe(
      'The pairing was removed from this computer before it finished, so this computer is not paired with the host. Pair again to use it.'
    )
  })

  it('ends the page with Done after the pairing was removed', () => {
    expect(failureWords({ kind: 'pairing_removed' }, 'reach.kala.to').action).toBe('done')
  })

  it('says that a newer pairing was started before this one finished, in the ruled words', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, ended('newer_pairing_started', null))
    expect((await screen.findByTestId('failure-sentence')).textContent).toBe(
      'A newer pairing was started on this computer before this one finished, so this one was not saved. Finish the newer pairing, or pair again.'
    )
  })

  it('ends the page with Done after a newer pairing was started', () => {
    expect(failureWords({ kind: 'newer_pairing_started' }, 'reach.kala.to').action).toBe('done')
  })

  it('says that the computer was paired with the host again before this pairing finished, in the ruled words', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, ended('paired_again', null))
    expect((await screen.findByTestId('failure-sentence')).textContent).toBe(
      'This computer was paired with the host again before this pairing finished, so this one was not saved. The newer pairing is in use.'
    )
  })

  it('ends the page with Done after the computer was paired with the host again', () => {
    expect(failureWords({ kind: 'paired_again' }, 'reach.kala.to').action).toBe('done')
  })

  // The tries line counts tries of the code that was charged. After an ending at which the invitation
  // can no longer be used, the code is spent, so no line says how many tries are left on it: not after
  // an ending that starts again, and not after one at which the host consumed or ended the invitation.
  it.each<[string, PairingFailure, string]>([
    ['an invitation the host consumed as expired', { kind: 'expired', tries_left: 3 }, 'Start again'],
    ['a host that restarted', { kind: 'host_restarted', tries_left: 3 }, 'Start again'],
    [
      'a dial lost after the host locked the invitation',
      { kind: 'host_unreachable', tries_left: 4, invitation_spent: true },
      'Start again'
    ],
    ['an owner who declined this device', { kind: 'declined', tries_left: 3 }, 'Done'],
    ['an owner who withdrew the invitation', { kind: 'withdrawn', tries_left: 3 }, 'Done'],
    [
      'a host that ended the invitation for too many wrong codes',
      { kind: 'host_tries_used', tries_left: 3 },
      'Enter a new code'
    ]
  ])('has no tries line after %s', async (_name, failure, label) => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, { state: 'ended', failure, mode: 'code', service: null })
    const sentence = await screen.findByTestId('failure-sentence')
    expect(screen.getByTestId('failure-action').textContent).toBe(label)
    expect(sentence.textContent).not.toMatch(/tr(y|ies) left/)
    expect(sentence.textContent).toBe(failureWords(failure, 'reach.kala.to').sentence)
  })

  it('keeps the tries line after an ending at which the invitation can still be used', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, ended('timed_out', 3))
    expect(screen.getByTestId('failure-action').textContent).toBe('Try again')
    expect((await screen.findByTestId('failure-sentence')).textContent).toBe(
      `${failureWords({ kind: 'timed_out' }, 'reach.kala.to').sentence} 3 tries left on this device.`
    )
  })

  it('names the service a pasted code went through when that attempt fails', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, {
      state: 'ended',
      failure: { kind: 'service_unreachable', tries_left: 4 },
      mode: 'code',
      service: 'pair.example.org'
    })
    const sentence = await screen.findByTestId('failure-sentence')
    expect(shown(sentence)).toBe(
      "pair.example.org could not be reached. Check this device's connection and try again. 4 tries left on this device."
    )
    expect(readAloud(sentence)).toBe(
      "pair dot example dot org could not be reached. Check this device's connection and try again. 4 tries left on this device."
    )
  })

  it('gives a direct invitation that failed its own words, and asks for it again', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, {
      state: 'ended',
      failure: { kind: 'not_authenticated', tries_left: null },
      mode: 'direct',
      service: null
    })
    expect((await screen.findByTestId('failure-sentence')).textContent).toBe(
      'The invitation did not work. Ask the host for a new one.'
    )
    const action = screen.getByTestId('failure-action')
    expect(action.textContent).toBe('Paste again')
    await userEvent.click(action)
    // Pasting again reads the clipboard, which holds nothing now.
    expect((await screen.findByTestId('paste-failure')).textContent).toMatch(
      /^The clipboard holds no invitation\./
    )
    attempt(controls, {
      state: 'ended',
      failure: { kind: 'did_not_finish', tries_left: null },
      mode: 'direct',
      service: null
    })
    expect((await screen.findByTestId('failure-action')).textContent).toBe('Paste again')
  })

  // KR-REQ-17.40: a managed relay that has no free capacity to admit a device is not a host that
  // cannot be reached, and the page says which it is, on both ways of pairing.
  it('tells a relay without free capacity from a host that is not there, for a code and for an invitation', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')

    attempt(controls, turnedAway(null, 20))
    const code = (await screen.findByTestId('failure-sentence')).textContent ?? ''
    expect(code).toMatch(/managed relay/)
    expect(code).not.toMatch(/could not be reached/)
    expect(screen.getByTestId('failure-action').textContent).toBe('Try again')

    attempt(controls, {
      state: 'ended',
      failure: { kind: 'relay_capacity', tries_left: null, retry_after_seconds: 20 },
      mode: 'direct',
      service: null
    })
    await waitFor(() => {
      expect(screen.getByTestId('failure-action').textContent).toBe('Paste again')
    })
    expect(screen.getByTestId('failure-sentence').textContent).toMatch(/managed relay/)
  })

  it('names an unknown failure kind only as not finished, with the generic action', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    attempt(controls, ended('a_kind_from_a_newer_build' as WaitlessKind, null))
    expect(await screen.findByRole('heading', { name: 'Pairing did not finish' })).toBeInTheDocument()
    expect(screen.getByTestId('failure-sentence').textContent).toMatch(/^Pairing did not finish/)
    expect(screen.getByTestId('failure-action').textContent).toBe('Try again')
  })

  it('returns to the code, selected, after the code did not work', async () => {
    const { controls } = start()
    const field = await screen.findByLabelText('Pairing code')
    await userEvent.type(field, 'aB3x-Yz7-9Qw')
    attempt(controls, ended('not_authenticated', 4))
    await userEvent.click(await screen.findByTestId('failure-action'))
    const again = await screen.findByLabelText('Pairing code')
    await waitFor(() => {
      expect(document.activeElement).toBe(again)
    })
    expect((again as HTMLInputElement).value).toBe('aB3x-Yz7-9Qw')
    expect((again as HTMLInputElement).selectionEnd).toBe('aB3x-Yz7-9Qw'.length)
  })

  it('lets go of the typed code once pairing ends, and keeps it only to try it again', async () => {
    const CODE = 'aB3x-Yz7-9Qw'
    const { controls } = start()
    const typed = async () => {
      const field = await screen.findByLabelText('Pairing code')
      await userEvent.clear(field)
      await userEvent.type(field, CODE)
    }
    const shown = async () =>
      (await screen.findByLabelText<HTMLInputElement>('Pairing code')).value
    const waiting: AttemptState = {
      state: 'awaiting_approval',
      value: 'f3c1 46fd',
      expires_at_ms: IN_FIVE_MINUTES,
      rights: [],
      authority: 'view sessions',
      grant_expires_at_ms: null
    }

    // Paired: the code is spent.
    await typed()
    attempt(controls, waiting)
    attempt(controls, {
      state: 'paired',
      host: { name: 'studio', owner: false, authority: 'view sessions', grant_expires_at_ms: null }
    })
    await userEvent.click(await screen.findByTestId('pairing-done'))
    expect(await shown()).toBe('')

    // Stopped while waiting for the owner.
    await typed()
    attempt(controls, waiting)
    await userEvent.click(await screen.findByTestId('stop-waiting'))
    expect(await shown()).toBe('')

    // Ended in a way no second try of the same code can mend.
    for (const kind of ['host_tries_used', 'declined', 'expired'] as const) {
      await typed()
      attempt(controls, ended(kind, 2))
      await userEvent.click(await screen.findByTestId('failure-action'))
      expect(await shown(), kind).toBe('')
    }

    // Ended in a way the same code may mend: it waits in the field.
    for (const kind of ['service_unreachable', 'no_host_answered', 'service_not_pairing'] as const) {
      await typed()
      attempt(controls, ended(kind, 2))
      await userEvent.click(await screen.findByTestId('failure-action'))
      expect(await shown(), kind).toBe(CODE)
    }
  })

  it('shows a pasted invitation as a summary, and pairs or cancels it', async () => {
    const { controls } = start()
    controls.setIntake('pasteboard', {
      invitation: {
        mode: 'direct',
        origin_host: null,
        names_another_origin: false,
        rights: ['session.view'],
        authority: 'view sessions',
        grant_expires_at_ms: null,
        expires_at_ms: IN_FIVE_MINUTES
      },
      failure: null,
      cleared: true,
      declined: false,
      cancelled: false
    })
    await userEvent.click(await screen.findByTestId('paste-invitation'))
    expect((await screen.findByTestId('invitation-summary')).textContent).toMatch(
      /^Invitation from a host on this network\. If approved, this computer can view sessions\. It expires in [45] minutes\.$/
    )
    expect(
      await screen.findByText('The invitation was taken from the clipboard and cleared from it.')
    ).toBeInTheDocument()
    await userEvent.keyboard('{Escape}')
    expect(await screen.findByRole('heading', { name: 'Pair with a host' })).toBeInTheDocument()
  })

  it('says when the clipboard holds no invitation', async () => {
    start()
    await userEvent.click(await screen.findByTestId('paste-invitation'))
    expect((await screen.findByTestId('paste-failure')).textContent).toBe(
      'The clipboard holds no invitation. Copy the invitation text from the host, then paste again.'
    )
  })

  // A phone offers the scanner and the picker beside the pasteboard, and a desktop
  // offers neither.
  it('offers the scanner and the picker only where the device reads a code', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    expect(screen.queryByTestId('scan-code')).toBeNull()
    expect(screen.queryByTestId('choose-photo')).toBeNull()
    act(() => {
      controls.setPairing({ sources: { camera: false, photo: true } })
    })
    expect(await screen.findByTestId('choose-photo')).toHaveTextContent('Choose a photo')
    expect(screen.queryByTestId('scan-code')).toBeNull()
    act(() => {
      controls.setPairing({ sources: { camera: true, photo: true } })
    })
    expect(await screen.findByTestId('scan-code')).toHaveTextContent('Scan code')
    expect(screen.getByText(/Scan the QR code your host shows/)).toBeInTheDocument()
  })

  it('takes an invitation in from the camera and from a picture, and names none of what it holds', async () => {
    const { controls } = start()
    act(() => {
      controls.setPairing({ sources: { camera: true, photo: true } })
    })
    controls.setIntake('camera', {
      invitation: {
        mode: 'direct',
        origin_host: null,
        names_another_origin: false,
        rights: ['session.view'],
        authority: 'view sessions',
        grant_expires_at_ms: null,
        expires_at_ms: IN_FIVE_MINUTES
      },
      failure: null,
      cleared: false,
      declined: false,
      cancelled: false
    })
    await userEvent.click(await screen.findByTestId('scan-code'))
    expect((await screen.findByTestId('invitation-summary')).textContent).toMatch(
      /^Invitation from a host on this network\./
    )
    // Nothing is said of a clipboard the scanner did not touch.
    expect(screen.queryByText(/cleared from it/)).toBeNull()
    await userEvent.keyboard('{Escape}')
    await userEvent.click(await screen.findByTestId('choose-photo'))
    await waitFor(() => {
      expect(controls.intakes).toEqual(['camera', 'photo'])
    })
  })

  it('says nothing when the person closes the scanner, and tells a denied camera from a picture with no code', async () => {
    const { controls } = start()
    act(() => {
      controls.setPairing({ sources: { camera: true, photo: true } })
    })
    await userEvent.click(await screen.findByTestId('scan-code'))
    await waitFor(() => {
      expect(controls.intakes).toEqual(['camera'])
    })
    expect(screen.queryByTestId('paste-failure')).toBeNull()

    controls.setIntake('camera', {
      invitation: null,
      failure: 'camera_denied',
      cleared: false,
      declined: false,
      cancelled: false
    })
    await userEvent.click(screen.getByTestId('scan-code'))
    // A camera that is not allowed says so and offers the way to allow it, which opens the
    // application's own page in the system's settings.
    const denied = (await screen.findByTestId('paste-failure')).textContent ?? ''
    expect(denied).toMatch(/camera/)
    expect(denied).toMatch(/Settings/)
    await userEvent.click(screen.getByTestId('open-settings'))
    await waitFor(() => {
      expect(controls.settingsOpened.count).toBe(1)
    })

    controls.setIntake('photo', {
      invitation: null,
      failure: 'no_code_found',
      cleared: false,
      declined: false,
      cancelled: false
    })
    await userEvent.click(screen.getByTestId('choose-photo'))
    // A picture with no code is a different thing from a camera that is not allowed: it speaks of
    // the picture, says nothing of the camera, and offers no settings.
    await waitFor(() => {
      expect(screen.getByTestId('paste-failure').textContent).toMatch(/picture/)
    })
    expect(screen.getByTestId('paste-failure').textContent).not.toMatch(/camera/)
    expect(screen.queryByTestId('open-settings')).toBeNull()

    // A camera that could not be started is a fourth thing: not a refusal Settings can undo.
    controls.setIntake('camera', {
      invitation: null,
      failure: 'reader_failed',
      cleared: false,
      declined: false,
      cancelled: false
    })
    await userEvent.click(screen.getByTestId('scan-code'))
    await waitFor(() => {
      expect(screen.getByTestId('paste-failure').textContent).toMatch(/could not be started/)
    })
    expect(screen.getByTestId('paste-failure').textContent).not.toMatch(/Settings/)
    expect(screen.queryByTestId('open-settings')).toBeNull()
  })

  it('speaks of the picture, not the camera, when a picture could not be opened on a phone that has a camera', async () => {
    const { controls } = start()
    act(() => {
      controls.setPairing({ sources: { camera: true, photo: true } })
    })
    controls.setIntake('photo', {
      invitation: null,
      failure: 'reader_failed',
      cleared: false,
      declined: false,
      cancelled: false
    })
    await userEvent.click(await screen.findByTestId('choose-photo'))
    const told = (await screen.findByTestId('paste-failure')).textContent ?? ''
    expect(told).toMatch(/picture could not be opened/)
    expect(told).not.toMatch(/camera/)
  })

  // While the scanner or the picker is up, the person cannot start another intake.
  it('offers no second intake while one is under way', async () => {
    const { controls } = start()
    act(() => {
      controls.setPairing({ sources: { camera: true, photo: true } })
    })
    const release = controls.holdIntake('camera')
    await userEvent.click(await screen.findByTestId('scan-code'))
    await waitFor(() => {
      expect(screen.getByTestId('scan-code')).toBeDisabled()
    })
    expect(screen.getByTestId('choose-photo')).toBeDisabled()
    expect(screen.getByTestId('paste-invitation')).toBeDisabled()
    expect(controls.intakes).toEqual(['camera'])
    act(() => {
      release()
    })
    await waitFor(() => {
      expect(screen.getByTestId('scan-code')).toBeEnabled()
    })
    expect(screen.getByTestId('choose-photo')).toBeEnabled()
  })

  // Where a direct invitation is taken in with the scanner, trying it again is
  // scanning it again, never pasting.
  it('scans again after a direct invitation did not work, where the device has a scanner', async () => {
    const { controls } = start()
    act(() => {
      controls.setPairing({ sources: { camera: true, photo: false } })
    })
    attempt(controls, {
      state: 'ended',
      failure: { kind: 'not_authenticated', tries_left: null },
      mode: 'direct',
      service: null
    })
    expect(await screen.findByTestId('failure-sentence')).toHaveTextContent(/did not work/)
    expect(screen.getByTestId('failure-action')).toHaveTextContent('Scan again')
    await userEvent.click(screen.getByTestId('failure-action'))
    await waitFor(() => {
      expect(controls.intakes).toEqual(['camera'])
    })
  })

  it('lists the paired hosts under the entry, and draws no list when there are none', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    expect(screen.queryByTestId('paired-hosts')).toBeNull()
    act(() => {
      controls.setPairing({
        hosts: [
          { reference: 'studio-ref', in_use: false, name: 'studio', mark: '3fa9-1c07-b2e4-77ab', owner: true, authority: 'manage the host as an owner', grant_expires_at_ms: null, in_contact: true },
          { reference: 'box-ref', in_use: false, name: 'second computer', mark: '77bc-db3b-2424-b1f2', owner: false, authority: 'view sessions', grant_expires_at_ms: null, in_contact: null }
        ]
      })
    })
    const list = await screen.findByTestId('paired-hosts')
    expect(list.textContent).toContain('Owner')
    expect(list.textContent).toContain('In contact')
    expect(list.textContent).toContain('Can view sessions')
  })

  it('says why a host that was reached cannot be used, beside its being in contact', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    act(() => {
      controls.setPairing({
        hosts: [
          {
            reference: 'studio-ref',
            in_use: false,
            name: 'studio',
            mark: '3fa9-1c07-b2e4-77ab',
            owner: true,
            authority: 'manage the host as an owner',
            grant_expires_at_ms: null,
            in_contact: true,
            refusal: 'sign in to your account again: this device cannot ask for the lease'
          }
        ]
      })
    })
    const list = await screen.findByTestId('paired-hosts')
    expect(list.textContent).toContain('In contact')
    expect(screen.getByTestId('host-refusal')).toHaveTextContent(/sign in to your account again/)
  })

  it('shows the mark of each paired host beside its name, so two hosts of one name are two', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    act(() => {
      controls.setPairing({
        hosts: [
          { reference: 'kitchen-ref', in_use: false, name: 'kitchen-pc', mark: '3fa9-1c07-b2e4-77ab', owner: true, authority: 'manage the host as an owner', grant_expires_at_ms: null, in_contact: true },
          { reference: 'kitchen-ref-2', in_use: false, name: 'kitchen-pc', mark: '77bc-db3b-2424-b1f2', owner: false, authority: 'view sessions', grant_expires_at_ms: null, in_contact: null }
        ]
      })
    })
    const list = await screen.findByTestId('paired-hosts')
    const marks = within(list).getAllByTestId('host-mark')
    expect(marks.map((each) => each.textContent)).toEqual([
      'Mark 3fa9-1c07-b2e4-77ab',
      'Mark 77bc-db3b-2424-b1f2'
    ])
    // The mark is four groups, so that a narrow line breaks between them and never inside one.
    for (const each of marks) {
      expect([...each.querySelectorAll('.host-mark-group')].map((group) => group.textContent)).toHaveLength(4)
    }
  })

  it('reads the state once it is listening, so a change while it registers is not lost', async () => {
    const { port, controls } = fakeHost()
    const complete = controls.holdRegistrations()
    render(
      <AppProvider port={port} initialPlace={{ view: 'pairing' }}>
        <App />
      </AppProvider>
    )
    act(() => {
      controls.setPairing({ state: { state: 'working', stage: 'checking_code' } })
    })
    await act(async () => {
      complete()
      await Promise.resolve()
    })
    expect((await screen.findByTestId('pairing-status')).textContent).toBe('Checking the code')
  })

  it('keeps the words of a later try over a read of the records that answers after them', async () => {
    // The records are not open because the device is locked when the page reads them.
    window.history.replaceState(null, '', '/?pairing_records=locked')
    try {
      const { port, controls } = fakeHost()
      const answer = controls.holdPairingView()
      render(
        <AppProvider port={port} initialPlace={{ view: 'pairing' }}>
          <App />
        </AppProvider>
      )
      await act(async () => {
        await Promise.resolve()
      })
      // A try after the unlock fails for another cause, and the page hears the words for it first.
      act(() => {
        controls.failPairingRecords()
      })
      await act(async () => {
        answer()
        await Promise.resolve()
      })
      const words = (await screen.findByTestId('records-failure')).textContent ?? ''
      expect(words).toContain('could not be opened')
      expect(words).not.toContain('locked')
    } finally {
      window.history.replaceState(null, '', '/')
    }
  })

  // KR-REQ-10.18: the code entry's change action changes the rendezvous origin it names, before
  // an attempt starts.
  it('changes the service codes go through', async () => {
    start()
    await userEvent.click(await screen.findByTestId('change-service'))
    const input = await screen.findByTestId('service-input')
    await userEvent.clear(input)
    await userEvent.type(input, 'https://pair.example.org')
    await userEvent.click(screen.getByTestId('save-service'))
    await waitFor(() => {
      expect(screen.getByTestId('pairing-service').textContent).toBe('pair.example.org')
    })
    // A screen reader says the address as words, and does not read the written form.
    expect(isInaccessible(screen.getByText('pair dot example dot org'))).toBe(false)
    expect(isInaccessible(screen.getByTestId('pairing-service'))).toBe(true)
    // So does the announcement that the service changed, and it is made once, without the dots.
    const heard = regionsOf(document.body).flatMap(heardIn)
    expect(heard).toEqual(['Codes now go through pair dot example dot org.'])
    // The card on the screen shows the written address, and a screen reader moving to it reads the words.
    const written = screen.getByText('Codes now go through pair.example.org.')
    expect(isInaccessible(written)).toBe(true)
    const card = written.closest<HTMLElement>('.toast')
    expect(card).not.toBeNull()
    if (card === null) return
    expect(isInaccessible(within(card).getByText('Codes now go through pair dot example dot org.'))).toBe(false)
  })

  // The pairing service names its host to the page without brackets and without a port, so an IPv6
  // service comes as bare groups of letters and colons.
  it('says an IPv6 service as words, in the sentence and in the announcement', async () => {
    start()
    await userEvent.click(await screen.findByTestId('change-service'))
    const input = await screen.findByTestId('service-input')
    await userEvent.clear(input)
    await userEvent.paste('https://[2001:db8::1]:8443')
    await userEvent.click(screen.getByTestId('save-service'))
    await waitFor(() => {
      expect(screen.getByTestId('pairing-service').textContent).toBe('2001:db8::1')
    })
    const sentence = screen.getByTestId('pairing-service').closest('p')
    expect(sentence).not.toBeNull()
    if (sentence === null) return
    expect(readAloud(sentence)).toBe('Codes go through 2001 colon db8 colon colon 1')
    expect(regionsOf(document.body).flatMap(heardIn)).toEqual(['Codes now go through 2001 colon db8 colon colon 1.'])
  })
})

function request(overrides: Partial<ConfirmationRequest> = {}): ConfirmationRequest {
  return {
    reference: 'r-1',
    host_name: 'studio',
    title: 'Add a device',
    detail: 'Confirm adding Pixel 8 (Android) to studio, which may view sessions for 60 minutes.',
    value: 'f3c1 46fd',
    facts: [],
    notice: null,
    statement: null,
    placement: null,
    reading: null,
    expires_at_ms: Date.now() + 110_000,
    checkable: true,
    ...overrides
  }
}

const NOTICE =
  "This package installs a native bridge: code in the application's own directory that runs with the application's permissions, outside the plugin sandbox. The publisher's own statement of what it does follows."

describe("the owner's confirmation of a repository and of an installation", () => {
  it('lists what the confirmation covers, one fact to a line, with addresses and hashes set apart', async () => {
    const { controls } = start({ view: 'attention' })
    act(() => {
      controls.setConfirmations({
        ceremony: 'touch_id',
        requests: [
          request({
            title: 'Trust a plugin repository',
            detail: 'Trust the plugin repository community on studio, served from repo.example.',
            value: null,
            facts: [
              { label: 'Name', value: 'community', code: false },
              { label: 'Metadata at', value: 'https://repo.example/metadata/', code: true },
              { label: 'Root', value: '1a2b3c4d 1a2b3c4d', code: true }
            ]
          })
        ]
      })
    })
    const facts = await screen.findByTestId('confirmation-facts')
    const labels = within(facts)
      .getAllByRole('term')
      .map((term) => term.textContent)
    expect(labels).toEqual(['Name', 'Metadata at', 'Root'])
    expect(within(facts).getByText('community').tagName).toBe('DD')
    expect(within(facts).getByText('https://repo.example/metadata/').tagName).toBe('DD')
    expect(
      within(facts).getByText('https://repo.example/metadata/').getAttribute('data-code')
    ).toBe('true')
    expect(within(facts).getByText('community').getAttribute('data-code')).toBeNull()
    expect(screen.queryByTestId('confirmation-notice')).toBeNull()
    expect(screen.queryByTestId('confirmation-statement')).toBeNull()
    // The button is where it is for every request.
    expect(screen.getByTestId('confirm-request').textContent).toBe('Confirm with Touch ID')
  })

  it("quotes the publisher's own words apart from this host's notice about a native bridge", async () => {
    const { controls } = start({ view: 'attention' })
    const words = 'Adds one registration file in the application’s directory, which it starts.'
    act(() => {
      controls.setConfirmations({
        ceremony: 'touch_id',
        requests: [
          request({
            title: 'Install a plugin',
            detail: 'Install kalareach/claude-code 0.3.0 from community on studio.',
            value: null,
            facts: [{ label: 'Plugin', value: 'kalareach/claude-code 0.3.0', code: true }],
            notice: NOTICE,
            statement: words
          })
        ]
      })
    })
    const notice = await screen.findByTestId('confirmation-notice')
    const statement = screen.getByTestId('confirmation-statement')
    expect(notice.textContent).toBe(NOTICE)
    expect(within(statement).getByText('The publisher says')).toBeInTheDocument()
    expect(within(statement).getByText(words).tagName).toBe('BLOCKQUOTE')
    expect(notice.contains(statement)).toBe(false)
    expect(statement.contains(notice)).toBe(false)
    expect(notice.textContent).not.toContain(words)
    // The host's own words come before the publisher's, which the host's notice says follow.
    expect(
      notice.compareDocumentPosition(statement) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy()
  })

  it("captions this host's reading of a command integration as the host's, apart from the publisher's words", async () => {
    const { controls } = start({ view: 'attention' })
    const words = 'Adds one registration file in the application’s directory, which it starts.'
    const reading = 'Runs "codex" in KalaReach sessions with these arguments added: "--remote".'
    const notice = 'This package changes how a command you run in a KalaReach session starts.'
    for (const publisher of [null, words]) {
      act(() => {
        controls.setConfirmations({
          ceremony: 'touch_id',
          requests: [
            request({
              title: 'Install a plugin',
              detail: 'Install kalareach/codex 0.3.0 from community on studio.',
              value: null,
              facts: [{ label: 'Plugin', value: 'kalareach/codex 0.3.0', code: true }],
              notice,
              statement: publisher,
              reading
            })
          ]
        })
      })
      const shown = await screen.findByTestId('confirmation-reading')
      expect(within(shown).getByText(reading).tagName).toBe('BLOCKQUOTE')
      expect(within(shown).queryByText('The publisher says')).toBeNull()
      expect(
        within(shown).getByText("This host's exact reading of the command integration")
      ).toBeInTheDocument()
      const quoted = screen.queryByTestId('confirmation-statement')
      if (publisher === null) {
        expect(quoted).toBeNull()
      } else {
        // The publisher's words stand in their own figure, before the host's reading, and the
        // reading is not inside the publisher's quote.
        expect(quoted).not.toBeNull()
        expect(within(quoted as HTMLElement).getByText(words)).toBeInTheDocument()
        expect((quoted as HTMLElement).textContent).not.toContain('"--remote"')
        expect(
          (quoted as HTMLElement).compareDocumentPosition(shown) & Node.DOCUMENT_POSITION_FOLLOWING
        ).toBeTruthy()
      }
    }
  })

  it("captions this host's reading of a placement as the host's, between the publisher's words and the integration reading", async () => {
    const { controls } = start({ view: 'attention' })
    const words = 'Adds one registration file for the application.'
    const placement =
      'This package places files for "Quill CLI" in a folder it chose: .quill/plugins/quill-bridge/ under your home folder, files plugin.json.'
    const reading = 'Runs "codex" in KalaReach sessions with these arguments added: "--remote".'
    act(() => {
      controls.setConfirmations({
        ceremony: 'touch_id',
        requests: [
          request({
            title: 'Install a plugin',
            detail: 'Install kalareach/quill 0.3.0 from community on studio.',
            value: null,
            facts: [{ label: 'Plugin', value: 'kalareach/quill 0.3.0', code: true }],
            statement: words,
            placement,
            reading
          })
        ]
      })
    })
    const shown = await screen.findByTestId('confirmation-placement')
    expect(within(shown).getByText(placement).tagName).toBe('BLOCKQUOTE')
    expect(within(shown).getByText("This host's exact reading of the placement")).toBeInTheDocument()
    expect(within(shown).queryByText('The publisher says')).toBeNull()
    const publisher = screen.getByTestId('confirmation-statement')
    expect(publisher.textContent).not.toContain('Quill CLI')
    const integration = screen.getByTestId('confirmation-reading')
    expect(
      publisher.compareDocumentPosition(shown) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy()
    expect(
      shown.compareDocumentPosition(integration) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy()
  })

  it('shows no statement for an installation whose release says nothing of a bridge', async () => {
    const { controls } = start({ view: 'attention' })
    act(() => {
      controls.setConfirmations({
        ceremony: 'touch_id',
        requests: [
          request({
            title: 'Install a plugin',
            value: null,
            facts: [{ label: 'Plugin', value: 'kalareach/example 0.1.0', code: true }]
          })
        ]
      })
    })
    expect(await screen.findByTestId('confirmation-facts')).toBeInTheDocument()
    expect(screen.queryByTestId('confirmation-notice')).toBeNull()
    expect(screen.queryByTestId('confirmation-statement')).toBeNull()
  })

  it('shows none of it for a request that could not be checked', async () => {
    const { controls } = start({ view: 'attention' })
    act(() => {
      controls.setConfirmations({
        ceremony: 'touch_id',
        requests: [request({ checkable: false, detail: null, value: null })]
      })
    })
    expect(await screen.findByTestId('cannot-check')).toBeInTheDocument()
    expect(screen.queryByTestId('confirmation-facts')).toBeNull()
  })
})

describe("the owner's confirmations", () => {
  it('heads Attention, with a button named for this computer’s ceremony', async () => {
    const { controls } = start({ view: 'attention' })
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [request()] })
    })
    const row = await screen.findByTestId('confirmation-row')
    expect(within(row).getByText('Add a device')).toBeInTheDocument()
    expect(within(row).getByTestId('confirm-request').textContent).toBe('Confirm with Touch ID')
    act(() => {
      controls.setConfirmations({ ceremony: 'windows_hello', requests: [request()] })
    })
    expect((await screen.findByTestId('confirm-request')).textContent).toBe(
      'Confirm with Windows Hello'
    )
    act(() => {
      controls.setConfirmations({ ceremony: 'password', requests: [request()] })
    })
    expect((await screen.findByTestId('confirm-request')).textContent).toBe(
      'Confirm with your password'
    )
  })

  it('offers nothing to press on a computer with no ceremony, or for a request it cannot check', async () => {
    const { controls } = start({ view: 'attention' })
    act(() => {
      controls.setConfirmations({ ceremony: 'none', requests: [request()] })
    })
    expect(await screen.findByTestId('no-ceremony')).toBeInTheDocument()
    expect(screen.queryByTestId('confirm-request')).toBeNull()
    act(() => {
      controls.setConfirmations({
        ceremony: 'touch_id',
        requests: [request({ checkable: false, detail: null, value: null })]
      })
    })
    expect(await screen.findByTestId('cannot-check')).toBeInTheDocument()
    expect(screen.queryByTestId('confirm-request')).toBeNull()
  })

  it('reviews by reference alone, and says how it ended', async () => {
    const { controls } = start({ view: 'attention' })
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [request()] })
    })
    await userEvent.click(await screen.findByTestId('confirm-request'))
    await waitFor(() => {
      expect(controls.reviewed).toEqual(['r-1'])
    })
    expect(await screen.findByText('Confirmed. studio can go ahead.')).toBeInTheDocument()
  })

  it('says a review whose answer the host never acknowledged is not known, not that nothing changed', async () => {
    const { controls } = start({ view: 'attention' })
    controls.setReviewOutcome('unknown')
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [request()] })
    })
    await userEvent.click(await screen.findByTestId('confirm-request'))
    expect(
      await screen.findByText('studio did not say whether it took the confirmation.')
    ).toBeInTheDocument()
    expect(screen.queryByText('Not confirmed. Nothing changed.')).toBeNull()
  })

  it('hides a request with Not now, without answering it', async () => {
    const { controls } = start({ view: 'attention' })
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [request()] })
    })
    await userEvent.click(await screen.findByTestId('not-now'))
    await waitFor(() => {
      expect(screen.queryByTestId('confirmation-row')).toBeNull()
    })
    expect(controls.reviewed).toEqual([])
  })

  it('reads the requests once it is listening, so one asked while it registers is shown', async () => {
    const { port, controls } = fakeHost()
    const complete = controls.holdRegistrations()
    render(
      <AppProvider port={port} initialPlace={{ view: 'attention' }}>
        <App />
      </AppProvider>
    )
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [request()] })
    })
    await act(async () => {
      complete()
      await Promise.resolve()
    })
    expect(await screen.findByTestId('confirmation-row')).toBeInTheDocument()
  })

  it('announces a new request on any screen, and Review opens it in Attention with focus on it', async () => {
    const { controls } = start({ view: 'sessions' })
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [request()] })
    })
    const toast = (await screen.findByText('studio needs your confirmation')).closest<HTMLElement>(
      '.toast'
    )
    expect(toast).not.toBeNull()
    await userEvent.click(within(toast!).getByRole('button', { name: 'Review' }))
    const row = await screen.findByTestId('confirmation-row')
    await waitFor(() => {
      expect(row.contains(document.activeElement)).toBe(true)
    })
    expect(screen.getByRole('heading', { name: 'What needs you' })).toBeInTheDocument()
  })

  it('announces requests that arrive together in one message, and Review focuses the first', async () => {
    const { controls } = start({ view: 'sessions' })
    act(() => {
      controls.setConfirmations({
        ceremony: 'touch_id',
        requests: [
          request({ reference: 'r-1', title: 'Add a device' }),
          request({ reference: 'r-2', title: 'Issue an invitation', value: null })
        ]
      })
    })
    const toast = (await screen.findByText('2 requests need your confirmation')).closest<HTMLElement>(
      '.toast'
    )
    expect(toast).not.toBeNull()
    await userEvent.click(within(toast!).getByRole('button', { name: 'Review' }))
    const first = (await screen.findByText('Add a device')).closest('li')
    await waitFor(() => {
      expect(document.activeElement).toBe(first)
    })
  })

  it('adds a request that arrives while the announcement has focus to that message, and keeps focus', async () => {
    const { controls } = start({ view: 'sessions' })
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [request({ reference: 'r-1' })] })
    })
    const toast = (await screen.findByText('studio needs your confirmation')).closest<HTMLElement>(
      '.toast'
    )
    const review = within(toast!).getByRole('button', { name: 'Review' })
    act(() => {
      review.focus()
    })
    act(() => {
      controls.setConfirmations({
        ceremony: 'touch_id',
        requests: [request({ reference: 'r-1' }), request({ reference: 'r-2', host_name: 'build-box' })]
      })
    })
    expect(await screen.findByText('2 requests need your confirmation')).toBeInTheDocument()
    expect(document.activeElement).toBe(review)
  })

  it('says a new arrival again though the number waiting stays the same, keeping its Review button', async () => {
    const { controls } = start({ view: 'sessions' })
    const invitation = request({ reference: 'r-2', title: 'Issue an invitation', value: null })
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [request({ reference: 'r-1' }), invitation] })
    })
    const said = await screen.findByText('2 requests need your confirmation')
    const toast = said.closest<HTMLElement>('.toast')!
    const review = within(toast).getByRole('button', { name: 'Review' })
    const region = document.querySelector<HTMLElement>('[data-announcements]')!
    const first = region.querySelector('p')
    expect(first).toHaveTextContent('2 requests need your confirmation')
    act(() => {
      controls.setConfirmations({
        ceremony: 'touch_id',
        requests: [
          invitation,
          request({ reference: 'r-3', title: 'Widen what devices may do', value: null })
        ]
      })
    })
    // The words are said again, as a new paragraph in the live region, though they read the same.
    await waitFor(() => {
      expect(region.querySelector('p')).not.toBe(first)
    })
    expect(region.querySelector('p')).toHaveTextContent('2 requests need your confirmation')
    expect(within(toast).getByRole('button', { name: 'Review' })).toBe(review)
    await userEvent.click(review)
    const newest = (await screen.findByText('Widen what devices may do')).closest('li')
    await waitFor(() => {
      expect(document.activeElement).toBe(newest)
    })
  })

  it('keeps an announcement while the pointer is on it or focus is in it, in either order', async () => {
    vi.useFakeTimers()
    try {
      const { controls } = start({ view: 'sessions' })
      await act(async () => {
        for (let turn = 0; turn < 10; turn++) await Promise.resolve()
      })
      act(() => {
        controls.setConfirmations({ ceremony: 'touch_id', requests: [request({ reference: 'r-1' })] })
      })
      const message = 'studio needs your confirmation'
      const toast = screen.getByText(message).closest<HTMLElement>('.toast')!
      const review = within(toast).getByRole('button', { name: 'Review' })

      // The pointer rests on it, focus moves in, and the pointer leaves: focus still holds it.
      fireEvent.pointerEnter(toast)
      act(() => {
        review.focus()
      })
      fireEvent.pointerLeave(toast)
      act(() => {
        vi.advanceTimersByTime(20_000)
      })
      expect(screen.queryByText(message)).not.toBeNull()

      // The pointer comes back, and focus leaves: the pointer still holds it.
      fireEvent.pointerEnter(toast)
      act(() => {
        review.blur()
      })
      act(() => {
        vi.advanceTimersByTime(20_000)
      })
      expect(screen.queryByText(message)).not.toBeNull()

      // Once both have left, it goes in its own time.
      fireEvent.pointerLeave(toast)
      act(() => {
        vi.advanceTimersByTime(8_100)
      })
      expect(screen.queryByText(message)).toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })

  it('takes a leaving row away at once after keyboard input, and fades it after a pointer', async () => {
    const { controls } = start({ view: 'attention' })
    const one = request({ reference: 'r-1', title: 'Add a device' })
    const two = request({ reference: 'r-2', title: 'Issue an invitation', value: null })
    const settle = () =>
      act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 30))
      })
    try {
      document.documentElement.dataset.input = 'keyboard'
      act(() => {
        controls.setConfirmations({ ceremony: 'touch_id', requests: [one, two] })
      })
      await screen.findByText('Add a device')
      act(() => {
        controls.setConfirmations({ ceremony: 'touch_id', requests: [two] })
      })
      await settle()
      expect(screen.queryByText('Add a device')).toBeNull()

      document.documentElement.dataset.input = 'pointer'
      act(() => {
        controls.setConfirmations({ ceremony: 'touch_id', requests: [] })
      })
      await settle()
      expect(screen.queryByText('Issue an invitation')).not.toBeNull()
      await waitFor(() => {
        expect(screen.queryByText('Issue an invitation')).toBeNull()
      })
    } finally {
      delete document.documentElement.dataset.input
    }
  })

  it('keeps a request set aside with Not now until it expires, whatever screen comes between', async () => {
    const { controls } = start({ view: 'attention' })
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [request()] })
    })
    await userEvent.click(await screen.findByTestId('not-now'))
    await waitFor(() => {
      expect(screen.queryByTestId('confirmation-row')).toBeNull()
    })
    await userEvent.click(screen.getByRole('button', { name: 'Sessions' }))
    await userEvent.click(screen.getByRole('button', { name: /^Attention/ }))
    expect(await screen.findByRole('heading', { name: 'What needs you' })).toBeInTheDocument()
    expect(screen.queryByTestId('confirmation-row')).toBeNull()
    expect(screen.queryByLabelText(/waiting for confirmation/)).toBeNull()
  })

  it('says the owner’s value one character at a time to a screen reader, and once', async () => {
    const { controls } = start({ view: 'attention' })
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [request()] })
    })
    const row = await screen.findByTestId('confirmation-row')
    const value = within(row).getByTestId('confirmation-value')
    expect(value.textContent).toContain('f 3 c 1, 4 6 f d')
    expect(within(value).getByText('f3c1 46fd').getAttribute('aria-hidden')).toBe('true')
    // Everything a screen reader reads in the row says the value only spelled.
    const read = [...row.querySelectorAll('*')]
      .filter((element) => element.closest('[aria-hidden="true"]') === null)
      .map((element) =>
        [...element.childNodes]
          .filter((node) => node.nodeType === Node.TEXT_NODE)
          .map((node) => node.textContent)
          .join('')
      )
      .join(' ')
    expect(read).not.toContain('f3c1')
  })

  it('fades a request that went in its own row, and takes it away whatever arrives meanwhile', async () => {
    const { controls } = start({ view: 'attention' })
    const first = request({ reference: 'r-1', title: 'Add a device' })
    const second = request({ reference: 'r-2', title: 'Issue an invitation', value: null })
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [first, second] })
    })
    const leaving = (await screen.findByText('Add a device')).closest('li')
    expect(leaving).not.toBeNull()
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [second] })
    })
    // The same row fades: it keeps its place and its identity while it leaves.
    expect(leaving?.isConnected).toBe(true)
    expect(leaving?.getAttribute('data-leaving')).toBe('true')
    // Another update arrives while it fades; it still goes.
    act(() => {
      controls.setConfirmations({
        ceremony: 'touch_id',
        requests: [{ ...second, expires_at_ms: second.expires_at_ms - 1000 }]
      })
    })
    await waitFor(() => {
      expect(screen.queryByText('Add a device')).toBeNull()
    })
    expect(screen.getByText('Issue an invitation')).toBeInTheDocument()
  })

  it('counts waiting confirmations beside Attention', async () => {
    const { controls } = start({ view: 'attention' })
    act(() => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [request(), request({ reference: 'r-2' })] })
    })
    expect(await screen.findByLabelText('2 waiting for confirmation')).toBeInTheDocument()
  })
})

/** What the stop line says from the press until ten seconds pass without an answer. */
const STOPPING_LINE = 'Stopping the attempt.'

/** What it says when ten seconds have passed and the stop has not answered. */
const LATE_LINE =
  'This application has not confirmed that the stop is complete. If a system window asks for a password or a permission, answer it. If nothing changes, quit this application and open it again. The attempt may continue, and you can try to stop it again.'

const WAITING_FOR_THE_HOST: AttemptState = {
  state: 'awaiting_approval',
  value: 'f3c1 46fd',
  expires_at_ms: IN_FIVE_MINUTES,
  rights: [],
  authority: 'view sessions',
  grant_expires_at_ms: null
}

/** The turns that let a settled promise reach the page, when a test's timers are faked. */
async function settle(): Promise<void> {
  await act(async () => {
    for (let turn = 0; turn < 10; turn++) await Promise.resolve()
  })
}

/** Lets `ms` pass in a test whose timers are faked. */
function pass(ms: number): void {
  act(() => {
    vi.advanceTimersByTime(ms)
  })
}

describe('stopping an attempt', () => {
  it('shows at once that the attempt is being stopped and keeps the control from a second press', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    const stop = controls.holdStop()
    attempt(controls, WAITING_FOR_THE_HOST)
    fireEvent.click(await screen.findByTestId('stop-waiting'))
    expect(screen.queryByTestId('stop-line')).toHaveTextContent(STOPPING_LINE)
    expect(screen.queryByTestId('stop-waiting')).toHaveAttribute('aria-disabled', 'true')
    expect(screen.queryByTestId('stop-waiting')).toHaveAccessibleDescription(STOPPING_LINE)
    expect(screen.queryByTestId('stop-waiting')?.getAttribute('aria-describedby')).toBe(
      screen.queryByTestId('stop-line')?.id
    )
    fireEvent.click(screen.getByTestId('stop-waiting'))
    expect(controls.stops.count).toBe(1)
    act(() => {
      stop.answer()
    })
  })

  it('says that the attempt has not ended yet after ten seconds, promises no time and keeps waiting', async () => {
    vi.useFakeTimers()
    try {
      const { controls } = start()
      await settle()
      const stop = controls.holdStop()
      attempt(controls, WAITING_FOR_THE_HOST)
      pass(5_000)
      fireEvent.click(screen.getByTestId('stop-waiting'))
      pass(9_999)
      expect(screen.queryByTestId('stop-line')).toHaveTextContent(STOPPING_LINE)
      expect(screen.queryByTestId('stop-line')).not.toHaveTextContent('has not confirmed')
      pass(1)
      const late = screen.queryByTestId('stop-line')?.textContent
      expect(late).toBe(LATE_LINE)
      expect(late).not.toMatch(/second|minute|soon/i)
      expect(screen.queryByTestId('stop-waiting')).toHaveAttribute('aria-disabled', 'true')
      expect(screen.queryByTestId('stop-waiting')).toHaveAccessibleDescription(LATE_LINE)
      fireEvent.click(screen.getByTestId('stop-waiting'))
      expect(controls.stops.count).toBe(1)
      act(() => {
        stop.answer()
      })
    } finally {
      vi.useRealTimers()
    }
  })

  it('removes the line at an answer before ten seconds and shows nothing after it', async () => {
    vi.useFakeTimers()
    try {
      const { controls } = start()
      await settle()
      const stop = controls.holdStop()
      attempt(controls, WAITING_FOR_THE_HOST)
      fireEvent.click(screen.getByTestId('stop-waiting'))
      pass(9_000)
      expect(screen.queryByTestId('stop-line')).toHaveTextContent(STOPPING_LINE)
      act(() => {
        stop.answer()
      })
      await settle()
      // A later attempt shows its own screen, with the control as it stands then.
      attempt(controls, WAITING_FOR_THE_HOST)
      pass(20_000)
      expect(screen.queryByTestId('stop-line')).toBeEmptyDOMElement()
      expect(screen.queryByTestId('stop-waiting')).not.toHaveAttribute('aria-disabled', 'true')
      expect(controls.stops.count).toBe(1)
    } finally {
      vi.useRealTimers()
    }
  })

  it('replaces the late line with the answer', async () => {
    vi.useFakeTimers()
    try {
      const { controls } = start()
      await settle()
      const stop = controls.holdStop()
      attempt(controls, WAITING_FOR_THE_HOST)
      fireEvent.click(screen.getByTestId('stop-waiting'))
      pass(10_000)
      expect(screen.queryByTestId('stop-line')).toHaveTextContent(LATE_LINE)
      act(() => {
        stop.answer()
      })
      await settle()
      expect(screen.queryByTestId('stop-line')).toBeEmptyDOMElement()
      expect(
        screen.queryByText(
          'Stopped. The host keeps the request until it expires or the owner declines it.'
        )
      ).not.toBeNull()
      // A later attempt shows its own screen: neither the late words nor an inert control come back.
      attempt(controls, WAITING_FOR_THE_HOST)
      pass(20_000)
      expect(screen.queryByTestId('stop-line')).toBeEmptyDOMElement()
      expect(screen.queryByTestId('stop-waiting')).not.toHaveAttribute('aria-disabled', 'true')
    } finally {
      vi.useRealTimers()
    }
  })

  it('says the native words of a refused stop, clears the line and stops again on the next press', async () => {
    vi.useFakeTimers()
    try {
      const { controls } = start()
      await settle()
      const stop = controls.holdStop()
      attempt(controls, WAITING_FOR_THE_HOST)
      fireEvent.click(screen.getByTestId('stop-waiting'))
      pass(1_000)
      act(() => {
        stop.refuse('the attempt ended, but this computer could not confirm that what it stored is cleared')
      })
      await settle()
      expect(screen.queryByText(/could not confirm that what it stored is cleared/)).not.toBeNull()
      expect(screen.queryByTestId('stop-line')).toBeEmptyDOMElement()
      expect(screen.queryByTestId('stop-waiting')).not.toHaveAttribute('aria-disabled', 'true')
      // The next press stops again, with a wait of its own: the refused stop's timer is gone, so the
      // new line is not late until ten seconds after this press.
      const again = controls.holdStop()
      fireEvent.click(screen.getByTestId('stop-waiting'))
      pass(9_500)
      expect(controls.stops.count).toBe(2)
      expect(screen.queryByTestId('stop-line')).toHaveTextContent(STOPPING_LINE)
      expect(screen.queryByTestId('stop-line')).not.toHaveTextContent('has not confirmed')
      pass(1_000)
      expect(screen.queryByTestId('stop-line')?.textContent).toBe(LATE_LINE)
      act(() => {
        again.answer()
      })
    } finally {
      vi.useRealTimers()
    }
  })

  it('shares one guard between Stop waiting at both screens, Cancel, Escape, Done and the failure action', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    const invitation = {
      mode: 'direct' as const,
      origin_host: null,
      names_another_origin: false,
      rights: ['session.view'],
      authority: 'view sessions',
      grant_expires_at_ms: null,
      expires_at_ms: IN_FIVE_MINUTES
    }
    const callers: {
      readonly testId: string
      readonly show: () => void
      readonly press: (control: HTMLElement) => void
    }[] = [
      {
        testId: 'stop-waiting',
        show: () => {
          attempt(controls, WAITING_FOR_THE_HOST)
        },
        press: (control) => fireEvent.click(control)
      },
      {
        testId: 'stop-waiting',
        show: () => {
          attempt(controls, { state: 'reconnecting', value: null, expires_at_ms: null })
        },
        press: (control) => fireEvent.click(control)
      },
      {
        testId: 'cancel-invitation',
        show: () => {
          act(() => {
            controls.setPairing({ invitation })
          })
        },
        press: (control) => fireEvent.click(control)
      },
      {
        testId: 'cancel-invitation',
        show: () => {
          act(() => {
            controls.setPairing({ invitation })
          })
        },
        press: (control) => fireEvent.keyDown(control, { key: 'Escape' })
      },
      {
        testId: 'pairing-done',
        show: () => {
          attempt(controls, {
            state: 'paired',
            host: {
              name: 'studio',
              owner: false,
              authority: 'view sessions',
              grant_expires_at_ms: null
            }
          })
        },
        press: (control) => fireEvent.click(control)
      },
      {
        testId: 'failure-action',
        show: () => {
          attempt(controls, ended('service_unreachable', 2))
        },
        press: (control) => fireEvent.click(control)
      }
    ]
    let asked = 0
    for (const caller of callers) {
      const stop = controls.holdStop()
      caller.show()
      const control = await screen.findByTestId(caller.testId)
      caller.press(control)
      caller.press(control)
      asked += 1
      expect(controls.stops.count, caller.testId).toBe(asked)
      expect(screen.queryByTestId('stop-line'), caller.testId).toHaveTextContent(STOPPING_LINE)
      const described = screen.queryByTestId(caller.testId)?.getAttribute('aria-describedby')
      expect(described, caller.testId).toBe(screen.queryByTestId('stop-line')?.id)
      const inert = screen.queryByTestId(caller.testId)
      expect(inert, caller.testId).toHaveAttribute('aria-disabled', 'true')
      act(() => {
        stop.answer()
      })
      await waitFor(() => {
        expect(screen.queryByTestId('stop-line')).toBeEmptyDOMElement()
      })
    }
  })

  it('keeps explaining the inert Cancel when the screen goes idle with a newer invitation before the answer', async () => {
    vi.useFakeTimers()
    try {
      const { controls } = start()
      await settle()
      const stop = controls.holdStop()
      const newer = {
        mode: 'direct',
        origin_host: null,
        names_another_origin: false,
        rights: ['session.view'],
        authority: 'view sessions',
        grant_expires_at_ms: null,
        expires_at_ms: IN_FIVE_MINUTES
      } as const
      attempt(controls, WAITING_FOR_THE_HOST)
      fireEvent.click(screen.getByTestId('stop-waiting'))
      // The attempt has ended and the screen is idle again, with the invitation that a newer intake
      // holds on it, while the stop's own answer is still on its way.
      act(() => {
        controls.setPairing({ state: { state: 'idle' }, invitation: newer })
      })
      expect(screen.queryByTestId('cancel-invitation')).toHaveAttribute('aria-disabled', 'true')
      expect(screen.queryByTestId('cancel-invitation')).toHaveAccessibleDescription(STOPPING_LINE)
      expect(screen.queryByTestId('stop-line')).toHaveTextContent(STOPPING_LINE)
      pass(10_000)
      expect(screen.queryByTestId('stop-line')?.textContent).toBe(LATE_LINE)
      expect(screen.queryByTestId('cancel-invitation')).toHaveAccessibleDescription(LATE_LINE)
      fireEvent.click(screen.getByTestId('cancel-invitation'))
      expect(controls.stops.count).toBe(1)
      // The stop's answer leaves the newer invitation where it is. The fake's answer clears the
      // invitation that the stop itself took away, so the newer one is published again with it.
      act(() => {
        stop.answer()
        controls.setPairing({ invitation: newer })
      })
      await settle()
      expect(screen.queryByTestId('stop-line')).toBeEmptyDOMElement()
      expect(screen.queryByTestId('cancel-invitation')).toHaveAttribute('aria-disabled', 'false')
      expect(screen.queryByTestId('cancel-invitation')).not.toHaveAccessibleDescription()
    } finally {
      vi.useRealTimers()
    }
  })

  it('empties the line at the entry after a stop that began elsewhere, and keeps it after one that began at a pasted invitation', async () => {
    const { controls } = start()
    await screen.findByLabelText('Pairing code')
    const pasted = (): void => {
      act(() => {
        controls.setPairing({
          invitation: {
            mode: 'direct',
            origin_host: null,
            names_another_origin: false,
            rights: ['session.view'],
            authority: 'view sessions',
            grant_expires_at_ms: null,
            expires_at_ms: IN_FIVE_MINUTES
          }
        })
      })
    }
    // From a screen that waits for the host, the entry is the sign that the stop has taken effect.
    const first = controls.holdStop()
    attempt(controls, WAITING_FOR_THE_HOST)
    fireEvent.click(await screen.findByTestId('stop-waiting'))
    expect(screen.queryByTestId('stop-line')).toHaveTextContent(STOPPING_LINE)
    act(() => {
      controls.setPairing({ state: { state: 'idle' }, invitation: null })
    })
    expect(screen.queryByTestId('stop-waiting')).toBeNull()
    expect(screen.queryByTestId('stop-line')).toBeEmptyDOMElement()
    act(() => {
      first.answer()
    })
    await settle()
    expect(controls.stops.count).toBe(1)
    // From a pasted invitation, which is idle already, the entry is no such sign: the native stop
    // takes the invitation away first, and the answer is still to come.
    const second = controls.holdStop()
    pasted()
    fireEvent.click(await screen.findByTestId('cancel-invitation'))
    expect(screen.queryByTestId('stop-line')).toHaveTextContent(STOPPING_LINE)
    act(() => {
      controls.setPairing({ invitation: null })
    })
    expect(screen.queryByTestId('cancel-invitation')).toBeNull()
    expect(screen.queryByTestId('stop-line')).toHaveTextContent(STOPPING_LINE)
    act(() => {
      second.answer()
    })
    await waitFor(() => {
      expect(screen.queryByTestId('stop-line')).toBeEmptyDOMElement()
    })
    expect(controls.stops.count).toBe(2)
  })
})
