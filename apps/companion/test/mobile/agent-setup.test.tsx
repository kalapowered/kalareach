import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { agentEntry } from '../../src/model/agent'
import { Stream } from '../../src/mobile/session/Stream'
import { useStreamKeeper } from '../../src/mobile/session/stream-keeper'
import { fakeHost } from '../../src/host/fake'
import type { ConfirmationRequest, OwnerView, SetupList } from '../../src/host/port'
import { AgentSetup } from '../../src/mobile/session/AgentSetup'
import { SETTLE_MS } from '../../src/mobile/session/settle'

const offer = { plugin_id: 'agent', attempt: 'offered', previous_attempt: null, earlier_unknown: false, previous: null, label: 'OpenCode', reference: 'offer', status: 'available' } as const
const list: SetupList = { visit: 'visit', host_device_id: 'studio', environment_id: 'local', rows: [offer] }
function owner(changes: Partial<ConfirmationRequest> = {}): OwnerView {
  return {
    hosts_known: false,
    ceremony: 'face_id',
    requests: [{
      reference: 'review', host_name: 'Studio', title: 'Check OpenCode', detail: null, value: null,
      facts: [{ label: 'Release', value: '1.2', code: true }], notice: 'Access requested',
      placement: null, statement: null, reading: null, checkable: true, expires_at_ms: Date.now() + 60_000, ...changes
    }]
  }
}

let clock = 10000
const openings = { tokenOf: () => 'opening' }
beforeEach(() => {
  vi.spyOn(performance, 'now').mockImplementation(() => clock)
})
afterEach(() => {
  cleanup()
  vi.useRealTimers()
  vi.restoreAllMocks()
  localStorage.clear()
})

async function press(name: string, twice = false) {
  const target = await screen.findByRole('button', { name })
  clock += SETTLE_MS + 1
  await act(async () => {
    for (let i = 0; i < (twice ? 2 : 1); i += 1) {
      const event = new MouseEvent('click', { bubbles: true, cancelable: true, detail: 0 })
      Object.defineProperty(event, 'timeStamp', { value: clock })
      fireEvent(target, event)
    }
  })
}

function setup(review = owner(), offers = list) {
  const { port, controls } = fakeHost()
  controls.setSetup(offers, review, 'completed')
  const open = () => render(<AgentSetup prompt="free" port={port} session="shell" opening="opening" openings={openings} />)
  return { port, controls, open }
}

it('distinguishes an earlier unknown result from the new offer and review', async () => {
  const { controls, open } = setup(owner(), {
    ...list, rows: [{ ...offer, attempt: 'offered', previous_attempt: null, earlier_unknown: true, reference: 'fresh' }]
  })
  open()
  expect(await screen.findByText(/earlier setup request is unknown/)).toBeVisible()
  await press('Set up OpenCode', true)
  expect(screen.getByRole('region', { name: /Review setup/ })).toHaveTextContent(
    'The result of an earlier setup request is unknown. This is a new request.'
  )
  expect(controls.reviewed).toEqual([])
  await press('Cancel')
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:fresh', 'cancel:visit'])
  expect(controls.launches).toEqual([])
})

it('asks once, shows the exact review and finishes the original offer only after confirmation', async () => {
  const { controls, open, port } = setup()
  open()
  await press('Set up OpenCode', true)
  expect(screen.getByRole('heading', { name: /Review setup on Studio/ })).toHaveFocus()
  expect(screen.getByRole('region', { name: /Review setup on Studio/ })).toHaveTextContent(/\d+:\d+ left/)
  expect(screen.getByText('Access requested')).toBeVisible()
  expect(screen.getByText('1.2')).toBeVisible()
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer'])
  expect(controls.reviewed).toEqual([])
  await press('Confirm with Face ID', true)
  expect(controls.reviewed).toEqual(['review'])
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer', 'finish:offer', 'list:shell:opening'])
  expect(screen.getByRole('status')).toHaveTextContent('OpenCode: Previous request: Setup complete')
  expect((await port.setupList('shell', 'opening')).rows).toEqual([
    { ...offer, status: 'completed', previous: 'completed', previous_attempt: offer.attempt, attempt: null, reference: null }
  ])
  expect(screen.queryByRole('button', { name: /Set up|Confirm/ })).toBeNull()
  expect(controls.launches).toEqual([])
})

it.each(['not_confirmed', 'unknown', 'expired', 'cannot_check', 'no_ceremony'] as const)(
  'cancels the visit after %s without finishing', async (answer) => {
    const { controls, open } = setup()
    controls.setReviewOutcome(answer)
    open()
    await press('Set up OpenCode')
    await press('Confirm with Face ID')
    expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer', 'cancel:visit'])
    expect(screen.getByRole('status')).toHaveTextContent({
      expired: 'expired', unknown: 'Confirmation result unknown', cannot_check: 'Could not check',
      no_ceremony: 'Identity check unavailable', not_confirmed: 'not confirmed'
    }[answer])
  }
)

it.each(['expired', 'unchecked', 'multiple', 'unavailable'])('rejects a review marked %s', async (reason) => {
  const view = owner({ checkable: reason !== 'unchecked', expires_at_ms: Date.now() + (reason === 'expired' ? -1 : 30000) })
  const { controls, open } = setup({
    hosts_known: false,
    ceremony: reason === 'unavailable' ? 'none' : view.ceremony,
    requests: reason === 'multiple' ? [...view.requests, ...view.requests] : view.requests
  })
  open()
  await press('Set up OpenCode')
  expect(controls.reviewed).toEqual([])
  expect(controls.setupCalls.at(-1)).toBe('cancel:visit')
  expect(screen.getByRole('status')).toHaveTextContent(reason === 'expired' ? 'expired' : reason === 'unavailable' ? 'unavailable' : 'Could not check')
  expect(screen.queryByRole('button', { name: /Set up|Confirm/ })).toBeNull()
})

it('ignores an owner answer after the opening changes', async () => {
  const { port, controls, open } = setup()
  const token = vi.spyOn(openings, 'tokenOf')
  vi.spyOn(port, 'ownerConfirmationReview').mockImplementation(() => {
    token.mockReturnValue('elsewhere')
    return Promise.resolve('confirmed')
  })
  const screen = open()
  await press('Set up OpenCode')
  await press('Confirm with Face ID')
  screen.unmount()
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer', 'cancel:visit'])
})

it('cancels an outstanding owner review on hide and reads again on return', async () => {
  const { port, controls, open } = setup()
  const visibility = vi.spyOn(document, 'visibilityState', 'get')
  let release: () => void = () => { throw new Error('No review') }
  vi.spyOn(port, 'ownerConfirmationReview').mockImplementation(() => new Promise((resolve) => {
    release = () => { resolve('confirmed') }
  }))
  open()
  await press('Set up OpenCode')
  await press('Confirm with Face ID')
  expect(screen.getByRole('status')).toHaveTextContent('pending')
  visibility.mockReturnValue('hidden')
  fireEvent(document, new Event('visibilitychange'))
  expect(screen.queryByRole('button')).toBeNull()
  visibility.mockReturnValue('visible')
  fireEvent(document, new Event('visibilitychange'))
  await screen.findByRole('button', { name: 'Set up OpenCode' })
  await act(async () => { release() })
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer', 'cancel:visit', 'list:shell:opening'])
})

it('dismisses only this computer, environment and plugin and restores the offer locally', async () => {
  const { controls, open } = setup()
  const first = open()
  await press('Not now: OpenCode')
  expect(controls.setupCalls).toEqual(['list:shell:opening'])
  first.unmount()
  for (const other of [{ host_device_id: 'work' }, { environment_id: 'remote' }, { rows: [{ ...offer, plugin_id: 'other' }] }]) {
    const next = setup(owner(), { ...list, ...other }).open()
    await screen.findByRole('button', { name: 'Set up OpenCode' })
    next.unmount()
  }
  open()
  await press('Show hidden agents')
  expect(screen.getByRole('button', { name: 'Set up OpenCode' })).toBeVisible()
  expect(controls.reviewed).toEqual([])
})

it.each(['pending', 'unknown', 'refused', 'completed', 'excluded'] as const)(
  'offers no action for %s even with a reference', async (status) => {
    const { open } = setup(owner(), { ...list, rows: [{ ...offer, status }] })
    await act(async () => { open() })
    expect(screen.queryByRole('button', { name: /Set up|Confirm/ })).toBeNull()
    expect(screen.getByRole('status')).toBeVisible()
  }
)

it('keeps the setup result unknown after a lost finish without asking again', async () => {
  const { port, controls, open } = setup()
  const finish = vi.spyOn(port, 'setupFinish').mockRejectedValue(new Error('No answer'))
  open()
  await press('Set up OpenCode')
  await press('Confirm with Face ID')
  expect(finish).toHaveBeenCalledTimes(1)
  expect(screen.queryByRole('button', { name: /Set up|Confirm/ })).toBeNull()
  expect(screen.getByRole('status')).toHaveTextContent('result unknown')
  expect(controls.setupCalls.slice(-2)).toEqual(['cancel:visit', 'list:shell:opening'])
})

it('cancels a late list after exit', async () => {
  const { port, controls, open } = setup()
  let release: () => void = () => { throw new Error('No list') }
  vi.spyOn(port, 'setupList').mockImplementation(() => new Promise((resolve) => {
    release = () => { resolve(list) }
  }))
  const page = open()
  page.unmount()
  await act(async () => { release() })
  expect(controls.setupCalls).toEqual(['cancel:visit'])
})

it.each([
  ['unknown', 'completed', 'complete'],
  ['completed', 'excluded', 'unavailable'],
  ['completed', 'refused', 'refused'],
  ['unknown', 'pending', 'confirmation request']
] as const)('reconciles %s with %s on a fresh reading', async (answer, status, word) => {
  const { controls, open } = setup()
  open()
  await press('Set up OpenCode')
  controls.setSetup({ ...list, visit: 'next', rows: [
    { ...offer, status, reference: null, attempt: null, previous_attempt: 'offered',
      previous: status === 'completed' || status === 'refused' ? status : null },
    { ...offer, plugin_id: 'other', label: 'Codex', reference: 'other' }
  ] }, owner(), answer)
  await press('Confirm with Face ID')
  expect(screen.getAllByRole('status').some((node) => node.textContent?.includes(word))).toBe(true)
  if (answer === 'completed') expect(document.body).toHaveTextContent('Previous request: Setup complete')
  expect(screen.getByRole('button', { name: 'Set up Codex' })).toBeVisible()
  expect(screen.queryByRole('button', { name: 'Set up OpenCode' })).toBeNull()
  expect(controls.setupCalls.filter((call) => call.startsWith('finish'))).toEqual(['finish:offer'])
})

it.each(['host_device_id', 'environment_id'])('rejects a new %s after confirmation', async (field) => {
  const { controls, open } = setup()
  open()
  await press('Set up OpenCode')
  controls.setSetup({ ...list, [field]: 'other', visit: 'different' }, owner(), 'completed')
  await press('Confirm with Face ID')
  expect(screen.getByRole('status')).toHaveTextContent('changed')
  expect(controls.setupCalls.at(-1)).toBe('cancel:different-next')
})

it('refreshes after a failed read without repeating a request or a spend', async () => {
  const { port, controls, open } = setup()
  vi.spyOn(port, 'setupList').mockRejectedValueOnce(new Error('private'))
  open()
  expect(await screen.findByRole('status')).toHaveTextContent('Could not check')
  expect(document.body).not.toHaveTextContent('private')
  await press('Refresh setup')
  await press('Set up OpenCode')
  await press('Cancel')
  expect(screen.getByRole('status')).toHaveTextContent('cancelled')
  await press('Refresh setup')
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer', 'cancel:visit', 'list:shell:opening'])
  expect(controls.reviewed).toEqual([])
})

it('reads a recovered receipt without repeating setup', async () => {
  const { controls, open } = setup()
  controls.setSetup(list, owner(), 'unknown')
  open()
  await press('Set up OpenCode')
  await press('Confirm with Face ID')
  expect(screen.getByRole('status')).toHaveTextContent('unknown')
  controls.setSetup({
    ...list, visit: 'read', rows: [{ ...offer, reference: null, status: 'completed',
      attempt: null, previous_attempt: 'offered', previous: 'completed' }]
  }, owner(), 'completed')
  await press('Refresh setup')
  expect(screen.getByRole('status')).toHaveTextContent('complete')
  expect(controls.setupCalls.filter((call) => !call.startsWith('list') && !call.startsWith('cancel')))
    .toEqual(['ask:offer', 'finish:offer'])
  expect(controls.reviewed).toEqual(['review'])
})

it('expires a decision while the phone checks identity', async () => {
  const expires = Date.now() + 30000
  const { port, controls, open } = setup(owner({ expires_at_ms: expires }))
  vi.spyOn(port, 'ownerConfirmationReview').mockImplementation(() => {
    vi.spyOn(Date, 'now').mockReturnValue(expires)
    return Promise.resolve('confirmed')
  })
  open()
  await press('Set up OpenCode')
  await press('Confirm with Face ID')
  expect(screen.getByRole('status')).toHaveTextContent('expired')
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer', 'cancel:visit'])
})

it('expires idle offers and reads again only on request', async () => {
  const { controls, open } = setup()
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
  await act(async () => { open() })
  expect(screen.getByRole('button', { name: 'Set up OpenCode' })).toBeVisible()
  act(() => { vi.advanceTimersByTime(120_000) })
  expect(screen.getByRole('status')).toHaveTextContent('offer expired')
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:visit'])
  await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Refresh setup' })) })
  expect(screen.getByRole('button', { name: 'Set up OpenCode' })).toBeVisible()
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:visit', 'list:shell:opening'])
})

it('keeps the active decision when the first stream row arrives', async () => {
  const { port, controls } = setup()
  const entry = agentEntry('instance', {
    binding_revision: '1', kind: 'message', node: '0', observed_at: '0',
    omitted_text_bytes: '0', text: 'New message', turn_id: null
  })
  function Conversation({ message }: { readonly message: boolean }) {
    const keeper = useStreamKeeper()
    return (
      <Stream
        items={message ? [{ source: 'entry', ...entry }] : []}
        sends={[]} aim={null} earlierRun={false} caption={null} notes={[]} panel={null}
        launcher="ready"
        foot={<AgentSetup prompt="free" port={port} session="shell" opening="opening" openings={openings} />}
        emptyWords={null} openLink={() => undefined} session="shell" opening="opening" over={false}
        keeper={keeper}
      />
    )
  }
  const page = (message: boolean) => <AppProvider port={port}><Conversation message={message} /></AppProvider>
  const view = render(page(false))
  await press('Set up OpenCode')
  const button = screen.getByRole('button', { name: 'Confirm with Face ID' })
  button.focus()
  view.rerender(page(true))
  expect(screen.getByText('New message')).toBeInTheDocument()
  expect(button).toHaveFocus()
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer'])
  await press('Confirm with Face ID')
  expect(controls.reviewed).toEqual(['review'])
  expect(controls.setupCalls.filter((call) => call.startsWith('finish'))).toEqual(['finish:offer'])
})

it('reports an unanswered request before any decision', async () => {
  const { port, controls, open } = setup()
  vi.spyOn(port, 'setupAsk').mockRejectedValue(new Error('private'))
  open()
  await press('Set up OpenCode')
  expect(screen.getByRole('status')).toHaveTextContent('Setup did not start')
  expect(document.body).not.toHaveTextContent('private')
  expect(controls.reviewed).toEqual([])
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:visit'])
})

it('keeps a definite refusal when the host offers a fresh decision', async () => {
  const { controls, open } = setup()
  open()
  await press('Set up OpenCode')
  controls.setSetup({ ...list, rows: [{ ...offer, reference: 'new' }] }, owner(), 'refused')
  await press('Confirm with Face ID')
  expect(screen.getByRole('status')).toHaveTextContent('refused')
  expect(screen.queryByRole('button', { name: 'Set up OpenCode' })).toBeNull()
  await press('Refresh setup')
  expect(screen.getByRole('button', { name: 'Set up OpenCode' })).toBeVisible()
  expect(controls.reviewed).toEqual(['review'])
  expect(controls.setupCalls.filter((call) => call.startsWith('ask'))).toEqual(['ask:offer'])
})

it('keeps a review through a failed palette read and cancels on a new prompt', async () => {
  const { port, controls } = setup()
  const page = (prompt: string | undefined) =>
    <AgentSetup prompt={prompt} port={port} session="shell" opening="opening" openings={openings} />
  const view = render(page('one'))
  await press('Set up OpenCode')
  const heading = screen.getByRole('heading', { name: /Review setup on Studio/ })
  view.rerender(page(undefined))
  expect(heading).toHaveFocus()
  view.rerender(page('one'))
  expect(heading).toHaveFocus()
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer'])
  await act(async () => { view.rerender(page('two')) })
  expect(screen.getByRole('status')).toHaveTextContent('The session changed')
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer', 'cancel:visit', 'list:shell:opening'])
  expect(controls.reviewed).toEqual([])
})

it.each(['list', 'finish', 'refresh'])('bounds the wait for %s and ignores a late answer', async (step) => {
  const { port, open, controls } = setup()
  let release: () => void = () => { throw new Error('No pending call') }
  const hold = <T,>(reply: T) => new Promise<T>((resolve) => {
    release = () => { resolve(reply) }
  })
  if (step === 'list') vi.spyOn(port, 'setupList').mockImplementationOnce(() => hold(list))
  if (step === 'finish') vi.spyOn(port, 'setupFinish').mockImplementationOnce(() => hold('completed' as const))
  if (step === 'refresh') vi.spyOn(port, 'setupList').mockResolvedValueOnce(list).mockImplementationOnce(() => hold(list))
  if (step !== 'list') {
    open()
    await press('Set up OpenCode')
  }
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
  if (step === 'list') await act(async () => { open() })
  else {
    const button = screen.getByRole('button', { name: 'Confirm with Face ID' })
    clock += SETTLE_MS + 1
    const event = new MouseEvent('click', { bubbles: true, detail: 0 })
    Object.defineProperty(event, 'timeStamp', { value: clock })
    await act(async () => { fireEvent(button, event) })
  }
  act(() => { vi.advanceTimersByTime(30_000) })
  expect(screen.queryByRole('button', { name: 'Refresh setup' })).not.toBeNull()
  const status = screen.getByRole('status')
  expect(status).toHaveTextContent(step === 'list' ? 'Could not check' : step === 'finish' ? 'unknown' : 'Setup complete')
  expect(screen.getByRole('button', { name: 'Refresh setup' })).toBeVisible()
  await act(async () => { release() })
  expect(status).toBeVisible()
  if (step !== 'finish') expect(controls.setupCalls.at(-1)).toBe('cancel:visit')
  else expect(controls.setupCalls.filter((call) => call.startsWith('list'))).toHaveLength(1)
})

it.each(['completed', 'refused', 'not_sent', 'unknown'] as const)('keeps %s when the row disappears', async (result) => {
  const { open, controls } = setup()
  open()
  await press('Set up OpenCode')
  controls.setSetup({ ...list, rows: [] }, owner(), result)
  await press('Confirm with Face ID')
  const expected = { completed: 'Setup complete', refused: 'Setup refused', unknown: 'unknown', not_sent: 'not sent' }[result]
  expect(screen.getByRole('status')).toHaveTextContent(expected)
  await press('Refresh setup')
  expect(screen.getByRole('status')).toHaveTextContent(expected)
  expect(controls.reviewed).toEqual(['review'])
})

it('reports a recovered refusal beside a fresh offer without repeating setup', async () => {
  const { open, controls } = setup()
  open()
  await press('Set up OpenCode')
  controls.setSetup({ ...list, rows: [{ ...offer, previous_attempt: 'offered', attempt: 'new', previous: 'refused', reference: 'fresh' }] }, owner(), 'unknown')
  await press('Confirm with Face ID')
  expect(screen.getByRole('status')).toHaveTextContent('Previous request: Setup refused')
  await press('Refresh setup')
  expect(screen.getByRole('status')).toHaveTextContent('Previous request: Setup refused')
  expect(screen.getByRole('button', { name: 'Set up OpenCode' })).toBeVisible()
  expect(controls.reviewed).toEqual(['review'])
})

it('matches two refusals by attempt even when the second reply is lost', async () => {
  const { open, controls } = setup()
  open()
  await press('Set up OpenCode')
  const second = { ...offer, attempt: 'second', previous: 'refused', previous_attempt: 'offered', reference: 'again' } as const
  controls.setSetup({ ...list, visit: 'second', rows: [second] }, owner({ reference: 'review-again' }), 'refused')
  await press('Confirm with Face ID')
  await press('Refresh setup')
  await press('Set up OpenCode')
  const third = { ...second, reference: 'fresh', attempt: 'third', previous_attempt: 'second' }
  controls.setSetup({ ...list, visit: 'third', rows: [third] }, owner(), 'unknown')
  await press('Confirm with Face ID')
  expect(screen.getByRole('status')).toHaveTextContent('Setup refused')
  expect(screen.queryByRole('button', { name: 'Set up OpenCode' })).toBeNull()
  await press('Refresh setup')
  expect(screen.getByRole('button', { name: 'Set up OpenCode' })).toBeVisible()
  expect(screen.getByRole('status')).toHaveTextContent('Setup refused')
  expect(controls.reviewed).toEqual(['review', 'review-again'])
  expect(controls.setupCalls.filter((call) => call.startsWith('ask'))).toEqual(['ask:offer', 'ask:again'])
  expect(controls.setupCalls.filter((call) => call.startsWith('finish'))).toEqual(['finish:offer', 'finish:again'])
})

it('does not credit a different attempt with the result of a lost reply', async () => {
  const { open, controls } = setup()
  open()
  await press('Set up OpenCode')
  controls.setSetup({ ...list, rows: [{ ...offer, reference: 'fresh', attempt: 'new', previous_attempt: 'other', previous: 'completed' }] }, owner(), 'unknown')
  await press('Confirm with Face ID')
  expect(screen.getByRole('status')).toHaveTextContent('result unknown')
})

it('distinguishes a withheld spend from a confirmation that the host still holds', async () => {
  const { open, controls } = setup()
  open()
  await press('Set up OpenCode')
  controls.setSetup({ ...list, rows: [{ ...offer, reference: null, attempt: null, status: 'pending' }] }, owner(), 'not_sent')
  await press('Confirm with Face ID')
  expect(document.body).toHaveTextContent('request not sent')
  expect(document.body).toHaveTextContent('confirmation request')
  expect(document.body).not.toHaveTextContent('Setup pending')
})

it('shows an earlier completion separately from current exclusion', async () => {
  const { open } = setup(owner(), {
    ...list, rows: [{ ...offer, status: 'excluded', reference: null, previous: 'completed' }]
  })
  open()
  const status = await screen.findByRole('status')
  expect(status).toHaveTextContent('Setup unavailable')
  expect(status).toHaveTextContent('Previous request: Setup complete')
  expect(screen.queryByRole('button', { name: 'Set up OpenCode' })).toBeNull()
})

it('reports a failed identity check without sending setup', async () => {
  const { open, controls, port } = setup()
  vi.spyOn(port, 'ownerConfirmationReview').mockRejectedValue(new Error('No check'))
  open()
  await press('Set up OpenCode')
  await press('Confirm with Face ID')
  expect(screen.getByRole('status')).toHaveTextContent('Could not check this request. Setup did not start.')
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer', 'cancel:visit'])
})

it('refreshes an empty result only on request and offers setup without running a command', async () => {
  const { controls, open } = setup(owner(), { ...list, rows: [] })
  open()
  await screen.findByRole('button', { name: 'Refresh setup' })
  expect(screen.queryByRole('button', { name: 'Set up OpenCode' })).toBeNull()
  controls.setSetup({ ...list, visit: 'next' }, owner(), 'completed')
  expect(controls.setupCalls).toEqual(['list:shell:opening'])
  await press('Refresh setup')
  expect(await screen.findByRole('button', { name: 'Set up OpenCode' })).toBeVisible()
  expect(screen.queryByText('Found on this host')).toBeNull()
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:visit', 'list:shell:opening'])
  expect(controls.reviewed).toEqual([])
  expect(controls.launches).toEqual([])
})

it('drops a late refresh result when setup authority ends', async () => {
  const { controls, port, open } = setup(owner(), { ...list, rows: [] })
  const page = open()
  await screen.findByRole('button', { name: 'Refresh setup' })
  let release: () => void = () => { throw new Error('No refresh') }
  vi.spyOn(port, 'setupList').mockImplementationOnce(() => new Promise((resolve) => {
    release = () => { resolve({ ...list, visit: 'late' }) }
  }))
  await press('Refresh setup')
  page.rerender(<AgentSetup prompt={null} port={port} session="shell" opening="opening" openings={openings} />)
  await act(async () => { release() })
  expect(screen.queryByRole('group', { name: 'Agent setup' })).toBeNull()
  expect(document.body).not.toHaveTextContent('OpenCode')
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:visit', 'cancel:late'])
  expect(controls.launches).toEqual([])
})
