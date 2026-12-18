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
import { LOOK_BOUND_MS } from '../../src/mobile/session/useSetupLook'

const offer = { plugin_id: 'agent', attempt: 'offered', previous_attempt: null, earlier_unknown: false, previous: null, label: 'OpenCode', reference: 'offer', status: 'available' } as const
const list: SetupList = { visit: 'visit', host_device_id: 'studio', environment_id: 'local', rows: [offer], not_found: [] }
const ignore = (): void => undefined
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
  const open = () => render(<AgentSetup activePlugins={[]} prompt="free" port={port} session="shell" opening="opening" openings={openings} onNotFound={ignore} />)
  return { port, controls, open }
}

it('tells the palette the plugins whose program the host did not find when the look of the visit answers', async () => {
  const told: (readonly string[] | null)[] = []
  const { port } = setup(owner(), { ...list, not_found: ['kalareach/codex'] })
  render(
    <AgentSetup
      activePlugins={[]}
      prompt="free"
      port={port}
      session="shell"
      opening="opening"
      openings={openings}
      onNotFound={(ids) => { told.push(ids) }}
    />
  )
  expect(await screen.findByRole('button', { name: 'Set up OpenCode' })).toBeVisible()
  expect(told).toEqual([['kalareach/codex']])
})

it('tells the palette that its look gave no answer where the host cannot be read', async () => {
  const told: (readonly string[] | null)[] = []
  const { port } = setup()
  render(
    <AgentSetup
      activePlugins={[]}
      prompt="free"
      port={{ ...port, setupList: () => Promise.reject(new Error('The host did not answer.')) }}
      session="shell"
      opening="opening"
      openings={openings}
      onNotFound={(ids) => { told.push(ids) }}
    />
  )
  expect(await screen.findByText('Could not check agent setup')).toBeVisible()
  expect(told).toEqual([null])
})

it('tells the palette that its look gave no answer at the look’s bound, and tells no answer that comes after it', async () => {
  const told: (readonly string[] | null)[] = []
  const { port } = setup()
  let release: () => void = () => { throw new Error('No pending call') }
  vi.spyOn(port, 'setupList').mockImplementationOnce(() => new Promise<SetupList>((resolve) => {
    release = () => { resolve({ ...list, not_found: ['kalareach/codex'] }) }
  }))
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
  await act(async () => {
    render(
      <AgentSetup
        activePlugins={[]}
        prompt="free"
        port={port}
        session="shell"
        opening="opening"
        openings={openings}
        onNotFound={(ids) => { told.push(ids) }}
      />
    )
  })
  act(() => { vi.advanceTimersByTime(LOOK_BOUND_MS - 1) })
  expect(told).toEqual([])
  act(() => { vi.advanceTimersByTime(1) })
  expect(told).toEqual([null])
  // The sheet still waits for its own read, and draws it when it comes; the visit is not told of it.
  await act(async () => { release() })
  expect(told).toEqual([null])
  expect(screen.getByRole('button', { name: 'Set up OpenCode' })).toBeVisible()
})

it('tells the palette nothing where the visit made no look', async () => {
  const told: (readonly string[] | null)[] = []
  const { port } = setup(owner(), { ...list, not_found: ['kalareach/codex'] })
  render(
    <AgentSetup
      activePlugins={[]}
      prompt={null}
      port={port}
      session="shell"
      opening="opening"
      openings={openings}
      onNotFound={(ids) => { told.push(ids) }}
    />
  )
  await act(async () => { await Promise.resolve() })
  expect(told).toEqual([])
})

it('keeps the receipt in full unless exactly one active shortcut matches the completed plugin', async () => {
  const done = { ...offer, attempt: null, reference: null, status: 'completed', previous: 'completed',
    previous_attempt: 'offered' } as const
  const { port, controls } = setup(owner(), { ...list, rows: [done] })
  const content = (activePlugins: string[]) => (
    <AgentSetup activePlugins={activePlugins} prompt="free" port={port} session="shell" opening="opening" openings={openings} onNotFound={ignore} />
  )
  const page = render(content([]))
  const receipt = 'OpenCode: Previous request: Setup complete'
  expect(await screen.findByText(receipt)).toBeVisible()
  for (const ids of [['OpenCode'], ['agent', 'agent']]) {
    page.rerender(content(ids))
    expect(screen.getByText(receipt)).toBeVisible()
  }
  page.rerender(content(['agent']))
  expect(screen.getByText(receipt)).not.toBeVisible()
  fireEvent.click(screen.getByText('Setup complete'))
  expect(screen.getByText(receipt)).toBeVisible()
  page.rerender(content([]))
  expect(screen.getByText(receipt)).toBeVisible()
  expect(controls.setupCalls).toEqual(['list:shell:opening'])
  expect(controls.reviewed).toEqual([])
})

it.each(['unknown', 'pending', 'excluded', 'refused'] as const)(
  'keeps mixed setup history visible with a %s result', async (status) => {
    const done = { ...offer, attempt: null, reference: null, status: 'completed', previous: 'completed',
      previous_attempt: 'offered' } as const
    const other = { ...done, plugin_id: 'other', previous_attempt: 'second', label: 'Other', status, previous: null }
    const { port } = setup(owner(), { ...list, rows: [done, other] })
    render(<AgentSetup activePlugins={['agent']} prompt="free" port={port} session="shell" opening="opening" openings={openings} onNotFound={ignore} />)
    expect(await screen.findByText('OpenCode: Previous request: Setup complete')).toBeVisible()
    expect(screen.getByText(/^Other:/)).toBeVisible()
    expect(screen.getAllByRole('status')).toHaveLength(2)
  }
)

it('keeps an older unknown result beside a completed plugin with an active shortcut', async () => {
  const done = { ...offer, attempt: null, reference: null, status: 'completed', previous: 'completed',
    previous_attempt: 'offered', earlier_unknown: true } as const
  const { port } = setup(owner(), { ...list, rows: [done] })
  render(<AgentSetup activePlugins={['agent']} prompt="free" port={port} session="shell" opening="opening" openings={openings} onNotFound={ignore} />)
  const status = await screen.findByRole('status')
  expect(status).toHaveTextContent('Previous request: Setup complete')
  expect(status).toHaveTextContent('The result of an earlier setup request is unknown.')
  expect(status).toBeVisible()
})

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
        foot={<AgentSetup activePlugins={[]} prompt="free" port={port} session="shell" opening="opening" openings={openings} onNotFound={ignore} />}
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
    <AgentSetup activePlugins={[]} prompt={prompt} port={port} session="shell" opening="opening" openings={openings} onNotFound={ignore} />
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
  page.rerender(<AgentSetup activePlugins={[]} prompt={null} port={port} session="shell" opening="opening" openings={openings} onNotFound={ignore} />)
  await act(async () => { release() })
  expect(screen.queryByRole('group', { name: 'Agent setup' })).toBeNull()
  expect(document.body).not.toHaveTextContent('OpenCode')
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:visit', 'cancel:late'])
  expect(controls.launches).toEqual([])
})

async function setupTouch() {
  const { open, controls } = setup()
  const page = open()
  const button = await screen.findByRole('button', { name: 'Set up OpenCode' })
  vi.spyOn(button, 'getBoundingClientRect').mockReturnValue(new DOMRect(10, 10, 100, 48))
  clock += SETTLE_MS + 1
  const pointer = (type: string, pointerId = 17, clientX = 50) => {
    const event = new PointerEvent(type, { bubbles: true, pointerId, pointerType: 'touch', clientX, clientY: 30, button: 0 })
    Object.defineProperty(event, 'timeStamp', { value: clock })
    fireEvent(button, event)
  }
  const touch = (type: string, changed: number[], remaining: number[] = [], cancelable = true) => {
    const fingers = (ids: number[]) => ids.map(identifier => ({ identifier }))
    const event = Object.assign(new Event(type, { bubbles: true, cancelable }), {
      touches: fingers(remaining), changedTouches: fingers(changed)
    })
    fireEvent(button, event)
    return event.defaultPrevented
  }
  // Pointer IDs and touch identifiers belong to different sequences.
  pointer('pointerdown')
  expect(button).toHaveAttribute('data-pressed', 'true')
  expect(touch('touchstart', [7], [7])).toBe(false)
  return { button, controls, page, pointer, touch }
}

it('setup touch: only the original pointer opens the review and only its matching release is consumed', async () => {
  const { button, controls, pointer, touch } = await setupTouch()
  pointer('pointerup', 18)
  expect(button).toHaveAttribute('data-pressed', 'true')
  expect(controls.setupCalls).toEqual(['list:shell:opening'])
  pointer('pointerup')
  expect(button.isConnected).toBe(false)
  expect(touch('touchend', [7])).toBe(true)
  expect(touch('touchend', [7])).toBe(false)
  expect(await screen.findByRole('region', { name: 'Review setup on Studio' })).toHaveTextContent('Access requested')
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer'])
  expect(controls.reviewed).toEqual([])
  expect(controls.launches).toEqual([])
})

it('setup touch: a fresh backdrop click dismisses the review before the confirmation guard expires', async () => {
  const { controls, pointer, touch } = await setupTouch()
  pointer('pointerup')
  expect(touch('touchend', [7])).toBe(true)
  const review = await screen.findByRole('region', { name: 'Review setup on Studio' })
  // Keep performance.now() at the opening release for both actions.
  fireEvent.click(screen.getByRole('button', { name: 'Confirm with Face ID' }), { detail: 0 })
  expect(review.isConnected).toBe(true)
  expect(controls.reviewed).toEqual([])
  fireEvent.click(screen.getByTestId('sheet-scrim'), { detail: 1 })
  expect(review.isConnected).toBe(false)
  expect(screen.getByRole('status')).toHaveTextContent('OpenCode: Setup cancelled')
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer', 'cancel:visit'])
  expect(controls.reviewed).toEqual([])
  expect(controls.launches).toEqual([])
})

it('setup touch: disposal during a press leaves the next offer independent', async () => {
  const first = await setupTouch()
  first.page.unmount()
  expect(first.button.isConnected).toBe(false)
  first.pointer('pointerup')
  expect(first.touch('touchend', [7])).toBe(true)
  expect(first.touch('touchend', [7])).toBe(false)
  expect(first.controls.setupCalls).toEqual(['list:shell:opening', 'cancel:visit'])
  const next = await setupTouch()
  expect(next.controls.setupCalls).toEqual(['list:shell:opening'])
  next.pointer('pointerup')
  expect(next.touch('touchend', [7])).toBe(true)
  await screen.findByRole('region', { name: 'Review setup on Studio' })
  expect(next.controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer'])
  expect(next.controls.reviewed).toEqual([])
  expect(next.controls.launches).toEqual([])
})

it('setup touch: dragging off the offer leaves the release alone and disarms the listener', async () => {
  const { button, controls, page, pointer, touch } = await setupTouch()
  pointer('pointermove', 17, 150)
  expect(button).not.toHaveAttribute('data-pressed')
  pointer('pointerup', 17, 150)
  expect(button.isConnected).toBe(true)
  expect(touch('touchend', [7])).toBe(false)
  fireEvent.click(button, { detail: 1 })
  expect(controls.setupCalls).toEqual(['list:shell:opening'])
  page.unmount()
  expect(touch('touchend', [7])).toBe(false)
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:visit'])
})

for (const reason of ['cancel', 'second contact', 'other identifier', 'another finger down', 'joint release', 'uncancelable'] as const) {
  it('setup touch: drops the listener after ' + reason, async () => {
    const { button, controls, page, pointer, touch } = await setupTouch()
    if (reason === 'cancel') {
      pointer('pointercancel')
      expect(touch('touchcancel', [7])).toBe(false)
      pointer('pointerup')
      expect(button).not.toHaveAttribute('data-pressed')
    }
    if (reason === 'second contact') expect(touch('touchstart', [8], [7, 8])).toBe(false)
    page.unmount()
    expect(button.isConnected).toBe(false)
    if (reason === 'other identifier') expect(touch('touchend', [8])).toBe(false)
    if (reason === 'another finger down') expect(touch('touchend', [7], [8])).toBe(false)
    if (reason === 'joint release') expect(touch('touchend', [7, 8])).toBe(false)
    if (reason === 'uncancelable') expect(touch('touchend', [7], [], false)).toBe(false)
    expect(touch('touchend', [7])).toBe(false)
    expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:visit'])
    expect(controls.reviewed).toEqual([])
    expect(controls.launches).toEqual([])
  })
}
