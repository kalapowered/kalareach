import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'

import { fakeHost } from '../../src/host/fake'
import type { ConfirmationRequest, OwnerView, SetupList } from '../../src/host/port'
import { AgentSetup } from '../../src/mobile/session/AgentSetup'
import { SETTLE_MS } from '../../src/mobile/session/settle'

const offer = { plugin_id: 'agent', label: 'OpenCode', reference: 'offer', status: 'available' } as const
const list: SetupList = { visit: 'visit', host_device_id: 'studio', environment_id: 'local', rows: [offer] }
function owner(changes: Partial<ConfirmationRequest> = {}): OwnerView {
  return {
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
  const open = () => render(<AgentSetup port={port} session="shell" opening="opening" openings={openings} />)
  return { port, controls, open }
}

it('asks once, shows the exact review and finishes the original offer only after confirmation', async () => {
  const { controls, open } = setup()
  open()
  await press('Set up OpenCode', true)
  expect(screen.getByText('Access requested')).toBeVisible()
  expect(screen.getByText('1.2')).toBeVisible()
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer'])
  expect(controls.reviewed).toEqual([])
  await press('Confirm with Face ID', true)
  expect(controls.reviewed).toEqual(['review'])
  expect(controls.setupCalls).toEqual(['list:shell:opening', 'ask:offer', 'finish:offer', 'list:shell:opening'])
  expect(screen.getByRole('status')).toHaveTextContent('OpenCode: Setup complete')
  expect(screen.queryByRole('button')).toBeNull()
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
    expect(screen.getByRole('status')).toHaveTextContent(answer === 'unknown' ? 'result unknown' : 'refused')
  }
)

it.each(['expired', 'unchecked', 'multiple', 'unavailable'])('rejects a review marked %s', async (reason) => {
  const view = owner({ checkable: reason !== 'unchecked', expires_at_ms: Date.now() + (reason === 'expired' ? -1 : 30000) })
  const { controls, open } = setup({
    ceremony: reason === 'unavailable' ? 'none' : view.ceremony,
    requests: reason === 'multiple' ? [...view.requests, ...view.requests] : view.requests
  })
  open()
  await press('Set up OpenCode')
  expect(controls.reviewed).toEqual([])
  expect(controls.setupCalls.at(-1)).toBe('cancel:visit')
  expect(screen.queryByRole('button')).toBeNull()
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
    expect(screen.queryByRole('button')).toBeNull()
    expect(screen.queryByRole('status') !== null).toBe(status !== 'excluded')
  }
)

it('keeps the setup result unknown after a lost finish without asking again', async () => {
  const { port, controls, open } = setup()
  const finish = vi.spyOn(port, 'setupFinish').mockRejectedValue(new Error('No answer'))
  open()
  await press('Set up OpenCode')
  await press('Confirm with Face ID')
  expect(finish).toHaveBeenCalledTimes(1)
  expect(screen.getByRole('status')).toHaveTextContent('result unknown')
  expect(controls.setupCalls.at(-1)).toBe('cancel:visit')
  expect(screen.queryByRole('button')).toBeNull()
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
