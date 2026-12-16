import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { restore } from '../../src/mobile/model/lifecycle'
import { deviceStore, PROCESSING_KEY, SUBMISSIONS_KEY, writeRecord } from '../../src/mobile/model/store'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import type { AccountView } from '../../src/model/account'

const id = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const oldText = 'Check the totals.'
const newText = 'List the exceptions.'
const touch = { button: 0, pointerId: 27, pointerType: 'touch', isPrimary: true, clientX: 0, clientY: 0 }
const rights = ['session.view', 'agent.prompt', 'files.upload'] as const
const signedIn = (mark: string): AccountView => ({
  state: 'signed_in', email: null, name: null, usage_readable: false,
  machines_readable: false, generation: 'g', mark, outcome: null
})
const rows = () => restore(deviceStore(localStorage)).submissions
const button = (name: string) => screen.getByRole('button', { name })
type Method = 'Queue' | 'Send'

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

async function visit(surface: 'ios' | 'android') {
  vi.useFakeTimers()
  const { controls, port } = fakeHost()
  const { records } = controls
  controls.reachAsPhone({ rights, organisation: false })
  controls.account.set(signedIn('aa'))
  const offer = (method: Method) => {
    records.bindPlugin(id, 'kalareach/codex')
    records.withoutCapability(id, method === 'Queue' ? 'agent.prompt' : 'agent.prompt.queue')
    records.setCapability(id, method === 'Queue' ? 'agent.prompt.queue' : 'agent.prompt', 'qualified_available')
    return {
      subject: { session_id: id, application_instance_id: records.sessionAgents(id).instances.instances[0].application_instance_id },
      binding_revision: records.agentOf(id).binding.binding_revision
    }
  }
  // The old Queue has an action ID and no file. Its checked reply remains unknown.
  const target = offer('Queue')
  const opening = 'bc611b42-3e3f-4c81-81e7-a256ecc02ca6'
  await port.openSession({ sessionId: id, grantId: null, opening })
  controls.holdSendsAsReceived()
  const reply = await port.composerQueue({ target, draft_id: null, text: oldText }, opening)
  await port.leaveSession(id, opening)
  if (!reply.action_id) throw new Error('No Queue action')
  localStorage.setItem('kr.mobile.run', '1')
  const prior = {
    localId: 'local:' + id + ':e19d83cb-05af-4999-a438-dd9b1d8963a1',
    actionId: reply.action_id, label: oldText, text: oldText, state: 'unknown', createdAtMs: 0, error: null, opening, grantId: null,
    sentTo: { applicationInstanceId: target.subject.application_instance_id, agentBindingRevision: target.binding_revision },
    shown: { after: null, files: false, queued: true }, composerAction: 'queue', revision: '1'
  }
  expect(writeRecord(deviceStore(localStorage), SUBMISSIONS_KEY, [prior])).toBe(true)
  controls.readReceiptsAs('unknown', 'unknown', 'unknown', 'unknown')
  const submit = vi.spyOn(port, 'composerSubmit')
  const queue = vi.spyOn(port, 'composerQueue')
  const retarget = vi.spyOn(port, 'deviceDraftRetarget')
  const mount = async () => {
    render(<AppProvider port={port}>
      <MobileApp surface={surface} storage={localStorage} />
    </AppProvider>)
    await advance()
    await click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
    await click(screen.getByRole('button', { name: /Session 1\b/ }))
    const token = controls.standings.tokenOf(id)
    if (!token) throw new Error('No current phone opening')
    expect(controls.readActions).toContain(prior.actionId)
    expect(button('Review earlier prompt')).toBeEnabled()
    return token
  }
  const enter = async (method: Method, text: string) => {
    if (!screen.queryByRole('dialog', { name: 'Review earlier prompt' })) await click(button('Review earlier prompt'))
    await click(button('Write a new message'))
    const editor = screen.getByRole('textbox', { name: 'New message' })
    expect(editor).toHaveValue('')
    fireEvent.change(editor, { target: { value: text } })
    await advance()
    if (method === 'Send') {
      offer('Send')
      await advance(AGENT_READ_CADENCE_MS + 1)
      expect(button('Move new message here')).toHaveAccessibleDescription('Method changed. Send to Codex CLI')
      await advance(SETTLE_MS + 1)
      await click(button('Move new message here'))
    }
    const press = button(method + ' new message')
    expect(press).toBeEnabled()
    expect(editor).toHaveValue(text)
    return press
  }
  const unsent = (token: string) => {
    expect(controls.submissions, 'the held press sent across a connection resync').toBe(1)
    expect(queue).not.toHaveBeenCalled()
    expect(submit).not.toHaveBeenCalled()
    expect(controls.standings.tokenOf(id)).toBe(token)
    expect(rows()).toEqual([prior])
    expect(retarget).not.toHaveBeenCalled()
    expect(controls.drafts.all()).toEqual([])
    expect(controls.pairedUploads.ended).toEqual([])
  }
  const sent = (method: Method, text: string, token: string, to: typeof target) => {
    expect(controls.submissions).toBe(2)
    expect(queue).toHaveBeenCalledTimes(Number(method === 'Queue'))
    expect(submit).toHaveBeenCalledTimes(Number(method === 'Send'))
    const body = { target: to, draft_id: null, text }
    if (method === 'Queue') expect(queue).toHaveBeenCalledWith(body, token, 'aa')
    else expect(submit).toHaveBeenCalledWith(body, token, undefined, 'aa')
    expect(rows()[0]).toEqual(prior)
    expect(rows()[1]).toMatchObject({ text, shown: { files: false, queued: method === 'Queue' } })
    expect(controls.standings.tokenOf(id)).toBe(token)
    expect(retarget).not.toHaveBeenCalled()
    expect(controls.drafts.all()).toEqual([])
    expect(controls.pairedUploads.ended).toEqual([])
  }
  return { port, controls, target, mount, enter, unsent, sent }
}

async function catchUp({ port, controls }: Awaited<ReturnType<typeof visit>>, resync: boolean) {
  const before = port.connectionLatest()
  if (!before) throw new Error('No current connection')
  const events: boolean[] = []
  const stop = port.watchConnection((state, reset) => {
    if (state.revision > before.revision) events.push(reset)
  }, failure => { throw failure })
  // The fake host retains 256 revisions. Only the inbox epoch changes, never the opening or rights.
  const missed = resync ? 257 : 1
  try {
    await act(async () => {
      for (let i = 1; i <= missed; i++) {
        controls.loseNextConnectionEvent()
        controls.setInboxEpoch(before.inbox_epoch + i)
      }
      controls.setInboxEpoch(before.inbox_epoch + 258)
    })
    await advance()
    expect(events).toEqual(resync ? [true] : [false, false])
    expect(port.connectionLatest()).toEqual({
      ...before, revision: before.revision + missed + 1, inbox_epoch: before.inbox_epoch + 258
    })
  } finally {
    stop()
  }
}

for (const surface of ['ios', 'android'] as const) {
  for (const method of ['Queue', 'Send'] as const) {
    for (const when of ['after replay', 'during the resync read', 'after the resync read'] as const) {
      it(surface + ' releases a held ' + method + ' ' + when + ' with identical rights', async () => {
        const p = await visit(surface)
        const token = await p.mount()
        const press = await p.enter(method, newText)
        const action = () => button(method + ' new message')
        const release = async () => {
          const control = action()
          fireEvent.pointerUp(control, touch)
          fireEvent.click(control, { detail: 1 })
          await advance()
        }
        const reads = p.controls.hold('sessionAgents')
        const delivery = p.controls.holdMutation()
        fireEvent.pointerDown(press, touch)
        expect(press).toHaveAttribute('data-pressed', 'true')
        try {
          await catchUp(p, when !== 'after replay')
          p.unsent(token)
          if (when === 'after replay') {
            expect(action()).toBeEnabled()
            await release()
            p.sent(method, newText, token, p.target)
            expect(delivery.count).toBe(1)
            return
          }
          if (when === 'during the resync read') {
            await release()
            p.unsent(token)
          }
          expect(action()).toBeDisabled()
          expect(reads.count).toBeGreaterThan(0)
          expect(delivery.count).toBe(0)
          expect(screen.getByRole('textbox', { name: 'New message' })).toHaveValue(newText)
        } finally {
          await act(async () => { reads.release() })
        }
        await advance(AGENT_READ_CADENCE_MS + 1)
        expect(action()).toBeEnabled()
        if (when === 'after the resync read') await release()
        await advance(SETTLE_MS + 1)
        p.unsent(token)
        expect(delivery.count).toBe(0)
        expect(screen.getByRole('textbox', { name: 'New message' })).toHaveValue(newText)
        fireEvent.pointerDown(action(), touch)
        expect(action()).toHaveAttribute('data-pressed', 'true')
        await release()
        p.sent(method, newText, token, p.target)
        expect(delivery.count).toBe(1)
      })
    }
  }
}
