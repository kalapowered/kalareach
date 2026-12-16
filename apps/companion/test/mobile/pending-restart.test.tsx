import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { SUBMISSIONS_KEY } from '../../src/mobile/model/store'
import { openRow } from './open-row'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const retry = () => screen.queryByTestId('composer-send-anyway')
const field = () => screen.getByRole('textbox', { name: 'Message this session' })

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem('kr.mobile.processing')
  localStorage.removeItem('kr.mobile.run')
})

for (const state of ['received', 'accepted', 'dispatching'] as const) {
  it('keeps ordinary retry off for a restored ' + state + ' receipt', async () => {
    const { controls, port } = fakeHost()
    controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
    const mount = async () => {
      const person = userEvent.setup()
      render(<AppProvider port={port}><MobileApp surface="android" storage={localStorage} /></AppProvider>)
      await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
      await openRow(person)
      return person
    }
    const first = await mount()
    const submit = vi.spyOn(port, 'composerSubmit')
    controls.holdSendsAsReceived()
    controls.readReceiptsAs('unknown')
    await first.type(field(), 'Check the report.')
    await first.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => expect(retry()).toBeEnabled())
    const id = controls.readActions[0]
    expect(id).toBeTruthy()
    const lookup = port.actionRead.bind(port)
    let revision = '9'
    const read = vi.spyOn(port, 'actionRead').mockImplementation(async (...args) => {
      const answer = await lookup(...args)
      return { ...answer, receipt: { ...answer.receipt, revision } }
    })
    const wake = async (result: typeof state | 'unknown') => {
      const n = read.mock.calls.length
      controls.readReceiptsAs(result)
      await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
      await waitFor(() => expect(read.mock.calls.length).toBeGreaterThan(n))
    }
    await wake(state)
    expect(retry()).toBeNull()
    cleanup()
    controls.failNextReceiptRead(id)
    const before = read.mock.calls.length
    const person = await mount()
    await waitFor(() => expect(read.mock.calls.length).toBeGreaterThan(before))
    expect(read.mock.calls.at(-1)?.[0]).toEqual({ session_id: SESSION, action_id: id })
    await waitFor(() => expect(field()).toHaveValue('Check the report.'))
    const held = () => {
      expect(retry()).toBeNull()
      expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
      expect(screen.queryByRole('button', { name: 'Review earlier prompt' })).toBeNull()
      expect(screen.getByText('The host is still processing the earlier prompt.')).toBeVisible()
      expect(submit).toHaveBeenCalledTimes(1)
      expect(controls.submissions).toBe(1)
    }
    held()
    revision = '8'
    await wake('unknown')
    held()
    revision = '10'
    await wake('unknown')
    await waitFor(() => expect(retry()).toBeEnabled())
    expect(controls.submissions).toBe(1)
    await person.click(screen.getByTestId('composer-send-anyway'))
    await waitFor(() => expect(submit).toHaveBeenCalledTimes(2))
    expect(submit.mock.calls[1][2]).toEqual({ action_id: id, revision: '10' })
    expect(controls.submissions).toBe(2)
  }, 30000)
}

for (const operation of ['Send', 'Queue'] as const) {
  it('retains the direct ' + operation + ' receipt before the first read completes', async () => {
    const { controls, port } = fakeHost()
    controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
    controls.holdSendsAsReceived()
    const mount = async () => {
      const person = userEvent.setup()
      render(<AppProvider port={port}><MobileApp surface="ios" storage={localStorage} /></AppProvider>)
      await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
      await openRow(person)
      return person
    }
    const first = await mount()
    const lookup = port.actionRead.bind(port)
    const read = vi.spyOn(port, 'actionRead').mockImplementation(() => new Promise<never>(() => undefined))
    await first.type(field(), 'Read the file list.')
    if (operation === 'Queue') await first.click(await screen.findByRole('button', { name: 'More ways to send' }))
    await first.click(await screen.findByRole('button', { name: operation }))
    await waitFor(() => expect(read).toHaveBeenCalled())
    const { action_id: id } = read.mock.calls[0][0]
    expect(controls.readActions).toEqual([])
    expect(controls.submissions).toBe(1)
    cleanup()
    read.mockRejectedValue(new Error('No contact with the receipt service.'))
    const previous = read.mock.calls.length
    const person = await mount()
    await waitFor(() => expect(read.mock.calls.length).toBeGreaterThan(previous))
    expect(read.mock.calls.at(-1)?.[0]).toEqual({ session_id: SESSION, action_id: id })
    expect(retry()).toBeNull()
    expect(screen.getByText('The host is still processing the earlier prompt.')).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Review earlier prompt' })).toBeNull()
    expect(controls.submissions).toBe(1)
    await person.clear(field())
    await person.type(field(), 'A different request')
    expect(retry()).toBeNull()
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
    read.mockImplementation(async (...args) => {
      const answer = await lookup(...args)
      return { ...answer, receipt: { ...answer.receipt, revision: '2' } }
    })
    controls.readReceiptsAs('unknown')
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
    await waitFor(() => expect(retry()).toBeEnabled())
    expect(controls.submissions).toBe(1)
    expect(controls.promptParams).toHaveLength(operation === 'Send' ? 1 : 0)
    expect(controls.queuedParams).toHaveLength(operation === 'Queue' ? 1 : 0)
    cleanup()
    read.mockRejectedValue(new Error('Unavailable again.'))
    const calls = read.mock.calls.length
    await mount()
    await waitFor(() => expect(read.mock.calls.length).toBeGreaterThan(calls))
    expect(screen.queryByText('The host is still processing the earlier prompt.')).toBeNull()
    expect(retry()).not.toBeNull()
    expect(controls.submissions).toBe(1)
  }, 30000)
}
