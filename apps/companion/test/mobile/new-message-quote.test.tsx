import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { restore } from '../../src/mobile/model/lifecycle'
import { deviceStore, PROCESSING_KEY, SUBMISSIONS_KEY, writeRecord } from '../../src/mobile/model/store'
import { SETTLE_MS } from '../../src/mobile/session/settle'

const id = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const oldText = 'Check the totals.'
const newText = 'List the exceptions.'
const rows = () => restore(deviceStore(localStorage)).submissions
const button = (name: string) => screen.getByRole('button', { name })
afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
  for (const key of ['kr.mobile.run', SUBMISSIONS_KEY, PROCESSING_KEY]) localStorage.removeItem(key)
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function click(control: HTMLElement) {
  fireEvent.click(control, { detail: 0 })
  await advance()
  await advance(SETTLE_MS + 1)
}

async function restoredSubmit(surface: 'ios' | 'android', mode: 'unique' | 'other' | 'ambiguous' | 'legacy' = 'unique') {
  vi.useFakeTimers()
  const { controls, port } = fakeHost()
  controls.reachAsPhone({ rights: mode === 'legacy' ? ['session.view', 'agent.prompt', 'files.upload'] :
    ['session.view', 'agent.prompt'] })
  const records = controls.records
  const offer = (method: 'Send' | 'Queue') => {
    records.bindPlugin(id, 'kalareach/codex')
    records.withoutCapability(id, method === 'Queue' ? 'agent.prompt' : 'agent.prompt.queue')
    records.setCapability(id, method === 'Queue' ? 'agent.prompt.queue' : 'agent.prompt', 'qualified_available')
    return {
      subject: { session_id: id, application_instance_id: records.sessionAgents(id).instances.instances[0].application_instance_id },
      binding_revision: records.agentOf(id).binding.binding_revision
    }
  }
  const target = offer('Send')
  const opening = 'bc611b42-3e3f-4c81-81e7-a256ecc02ca6'
  await port.openSession({ sessionId: id, grantId: null, opening })
  controls.holdSendsAsReceived()
  const reply = await port.composerSubmit({ target, draft_id: null, text: oldText }, opening)
  await port.leaveSession(id, opening)
  if (!reply.action_id) throw new Error('Missing Submit action')
  localStorage.setItem('kr.mobile.run', '1')
  const prior = {
    localId: 'local:' + id + ':e19d83cb-05af-4999-a438-dd9b1d8963a1',
    actionId: reply.action_id, label: oldText, text: oldText, state: 'unknown', createdAtMs: 0, error: null, opening, grantId: null,
    sentTo: { applicationInstanceId: target.subject.application_instance_id, agentBindingRevision: target.binding_revision },
    shown: { after: null, files: false, queued: false }, composerAction: 'submit', revision: '1'
  }
  const action = reply.action_id
  const other = { ...prior, localId: prior.localId.slice(0, -1) + '2' }
  const saved = mode === 'ambiguous' ? [prior, other] : mode === 'legacy'
    ? [prior, { ...other, actionId: null, shown: undefined, sentTo: undefined, composerAction: undefined }] : [prior]
  expect(writeRecord(deviceStore(localStorage), SUBMISSIONS_KEY, saved)).toBe(true)
  if (mode === 'other') records.moveBinding(id)
  const next = offer('Queue')
  controls.readReceiptsAs('unknown')
  render(<AppProvider port={port}><MobileApp surface={surface} storage={localStorage} /></AppProvider>)
  await advance()
  await click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
  await click(screen.getByRole('button', { name: /Session 1\b/ }))
  const token = controls.standings.tokenOf(id)
  expect(token).toBeTruthy()
  expect(token).not.toEqual(opening)
  expect(controls.readActions).toContain(action)
  await click(button('Review earlier prompt'))
  await click(button('Write a new message'))
  const area = screen.getByRole<HTMLTextAreaElement>('textbox', { name: 'New message' })
  fireEvent.change(area, { target: { value: newText } })
  area.setSelectionRange(2, 6, 'backward')
  expect(button('Queue new message')).toBeEnabled()
  expect(offer('Send')).toEqual(next)
  await advance(AGENT_READ_CADENCE_MS + 1)
  await advance(SETTLE_MS + 1)
  expect(button('Queue new message')).toBeDisabled()
  await click(button('Move new message here'))
  const send = button('Send new message')
  expect(send).toBeEnabled()
  const lookup = port.actionRead.bind(port)
  const original = port.composerSubmit.bind(port)
  const read = vi.spyOn(port, 'actionRead')
  const submit = vi.spyOn(port, 'composerSubmit')
  const queue = vi.spyOn(port, 'composerQueue')
  const kept = () => {
    expect(submit).not.toHaveBeenCalled()
    expect(queue).not.toHaveBeenCalled()
    expect(controls.submissions).toBe(1)
    expect(controls.drafts.all()).toEqual([])
    expect(controls.pairedUploads.ended).toEqual([])
    expect(area).toHaveFocus()
    expect(area).toHaveValue(newText)
    expect([area.selectionStart, area.selectionEnd, area.selectionDirection]).toEqual([2, 6, 'backward'])
  }
  const deliver = async (revision?: string) => {
    const expected = revision ? { action_id: action, revision } : undefined
    const at = read.mock.calls.length
    const pending = controls.holdMutation()
    // The scripted host normally ignores the reference. Reject a wrong one before it takes the text.
    submit.mockImplementationOnce((...args) => {
      if (args[2]?.action_id !== expected?.action_id || args[2]?.revision !== expected?.revision) {
        throw new Error('The earlier action does not match.')
      }
      return original(...args)
    })
    fireEvent.click(send, { detail: 0 })
    fireEvent.click(send, { detail: 0 })
    await advance()
    expect(submit).toHaveBeenCalledTimes(1)
    expect(submit.mock.calls[0][0]).toEqual({ target: next, text: newText, draft_id: null })
    expect(submit.mock.calls[0][1]).toBe(token)
    expect(submit.mock.calls[0][2]).toEqual(expected)
    expect(pending.count).toBe(1)
    if (revision) {
      expect(read).toHaveBeenCalledTimes(at + 1)
      expect(read.mock.calls[at][0]).toEqual({ action_id: action, session_id: id })
      expect(read.mock.calls[at][1]).toBe(token)
      expect(read.mock.invocationCallOrder[at]).toBeLessThan(submit.mock.invocationCallOrder[0])
    }
    expect(queue).not.toHaveBeenCalled()
    expect(rows().slice(0, saved.length)).toEqual(saved)
    expect(rows().at(-1)).toMatchObject({ text: newText, shown: { files: false, queued: false },
      sentTo: { applicationInstanceId: next.subject.application_instance_id, agentBindingRevision: next.binding_revision } })
    expect(controls.submissions).toBe(2)
    expect(controls.pairedUploads.ended).toEqual([])
  }
  return { action, controls, lookup, read, kept, deliver, send, token }
}


for (const surface of ['ios', 'android'] as const) {
  it(surface + ' quotes one fresh inline Submit after a method change', async () => {
    const p = await restoredSubmit(surface)
    p.kept()
    await p.deliver('1')
  })

  for (const mode of ['other', 'ambiguous', 'legacy'] as const) {
    it(surface + ' omits an inline reference for ' + mode + ' identity', async () => {
      const p = await restoredSubmit(surface, mode)
      p.kept()
      await p.deliver()
    })
  }

  it(surface + ' reviews an updated inline revision before sending', async () => {
    const p = await restoredSubmit(surface)
    p.read.mockImplementation(async (...args) => {
      const r = await p.lookup(...args)
      return { ...r, receipt: { ...r.receipt, revision: '2' } }
    })
    await click(p.send)
    p.kept()
    expect(p.send).toBeDisabled()
    await click(button('Review result'))
    expect(p.send).toBeEnabled()
    p.kept()
    await p.deliver('2')
  })

  it(surface + ' never quotes stale data when the fresh inline read fails', async () => {
    const p = await restoredSubmit(surface)
    p.controls.failNextReceiptRead(p.action)
    await click(p.send)
    p.kept()
    expect(p.read).toHaveBeenCalledTimes(1)
    expect(p.send).toBeEnabled()
    await p.deliver('1')
  })

  for (const fault of ['method', 'action', 'revision', 'version'] as const) {
    it(surface + ' refuses an inline read with a different ' + fault, async () => {
      const p = await restoredSubmit(surface)
      p.read.mockImplementationOnce(async (...args) => {
        const r = await p.lookup(...args)
        const receipt = { ...r.receipt }
        if (fault === 'method') receipt.method = 'agent.prompt.queue'
        if (fault === 'action') receipt.action_id = id
        if (fault === 'revision') receipt.revision = '0'
        if (fault === 'version') receipt.method_version = 2
        return { ...r, receipt }
      })
      await click(p.send)
      p.kept()
      expect(p.send).toBeEnabled()
      await p.deliver('1')
    })
  }

  for (const state of ['dispatching', 'applied'] as const) {
    it(surface + ' stops an inline quote when the host now says ' + state, async () => {
      const p = await restoredSubmit(surface)
      p.controls.readReceiptsAs(state)
      await click(p.send)
      p.kept()
      expect(p.send).toBeDisabled()
      const sheet = within(screen.getByRole('dialog'))
      expect(sheet.getByRole('status')).toHaveTextContent(state === 'dispatching'
        ? 'The host is still processing the earlier prompt.' : 'The host applied the earlier prompt.')
      if (state === 'applied') expect(button('Review result')).toBeEnabled()
      else expect(sheet.queryByRole('button', { name: 'Review result' })).toBeNull()
    })
  }
}
