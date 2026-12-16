import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { createRef, useImperativeHandle, type Ref } from 'react'
import { afterEach, expect, it, vi } from 'vitest'
import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider, useApp } from '../../src/app/state'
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
const field = () => screen.queryByRole('textbox', { name: 'New message' })
type Watch = Pick<ReturnType<typeof useApp>, 'account' | 'uploads'>
type Method = 'Queue' | 'Send'

function Probe({ watch }: { watch: Ref<Watch> }) {
  const { account, uploads } = useApp()
  useImperativeHandle(watch, () => ({ account, uploads }), [account, uploads])
  return null
}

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
    const watch = createRef<Watch>()
    render(<AppProvider port={port}>
      <Probe watch={watch} />
      <MobileApp surface={surface} storage={localStorage} />
    </AppProvider>)
    await advance()
    await click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
    await click(screen.getByRole('button', { name: /Session 1\b/ }))
    const token = controls.standings.tokenOf(id)
    if (!watch.current || !token) throw new Error('No current phone opening')
    expect(watch.current.account.current).toBe('aa')
    expect(controls.readActions).toContain(prior.actionId)
    expect(button('Review earlier prompt')).toBeEnabled()
    return { ...watch.current, token }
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
    expect(controls.submissions, 'stale visit dispatched the old editor text').toBe(1)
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
  return { controls, records, target, offer, mount, enter, unsent, sent }
}

for (const surface of ['ios', 'android'] as const) {
  for (const method of ['Queue', 'Send'] as const) {
    for (const changed of [false, true]) {
      it(surface + ' checks an inline ' + method + (changed ? ' across account changes' : ' with the same account'), async () => {
        const p = await visit(surface)
        const { account, uploads, token } = await p.mount()
        const press = await p.enter(method, newText)
        const before = account.changes
        const cycle = uploads.cycle
        const replies = p.controls.hold('accountStatus')
        const delivery = p.controls.holdMutation()
        fireEvent.pointerDown(press, touch)
        expect(press).toHaveAttribute('data-pressed', 'true')
        try {
          // The account events arrive while the button is down. Neither status read has answered.
          act(() => {
            p.controls.account.set(signedIn(changed ? 'bb' : 'aa'))
            p.controls.account.set(signedIn('aa'))
            expect(account.current).toBe('aa')
            expect(account.changes).toBe(before + (changed ? 2 : 0))
            expect(uploads.cycle).toBe(cycle)
            expect(p.controls.standings.tokenOf(id)).toBe(token)
            fireEvent.pointerUp(press, touch)
            fireEvent.click(press, { detail: 1 })
          })
          await advance()
          if (!changed) {
            p.sent(method, newText, token, p.target)
            expect(delivery.count).toBe(1)
            return
          }
          expect(replies.count).toBeGreaterThanOrEqual(2)
          p.unsent(token)
          expect(delivery.count).toBe(0)
        } finally {
          await act(async () => { replies.release() })
        }
        await advance(SETTLE_MS + 1)
        p.unsent(token)
        cleanup()
        p.records.restartAgent(id)
        const target = p.offer('Queue')
        expect(target).not.toEqual(p.target)
        const fresh = await p.mount()
        expect(fresh.token).not.toBe(token)
        const words = 'Check the new recipient.'
        const next = await p.enter(method, words)
        p.unsent(fresh.token)
        await click(next)
        p.sent(method, words, fresh.token, target)
        expect(delivery.count).toBe(1)
      })
    }
  }

  it(surface + ' waits for the agent after prompt access returns before Review', async () => {
    const p = await visit(surface)
    const { token } = await p.mount()
    const reads = p.controls.hold('sessionAgents')
    p.records.restartAgent(id)
    const target = p.offer('Queue')
    expect(target).not.toEqual(p.target)
    try {
      await act(async () => {
        p.controls.setRights(['session.view'])
        p.controls.setRights(rights)
      })
      await advance()
      expect(reads.count).toBeGreaterThan(0)
      const review = screen.queryByRole('button', { name: 'Review earlier prompt' })
      if (review) await click(review)
      const write = screen.queryByRole('button', { name: 'Write a new message' })
      if (write) await click(write)
      expect(field(), 'old agent read opened the editor before access was verified').toBeNull()
      p.unsent(token)
    } finally {
      await act(async () => { reads.release() })
    }
    await advance(AGENT_READ_CADENCE_MS + 1)
    expect(field()).toBeNull()
    p.unsent(token)
    const fresh = await p.enter('Queue', newText)
    p.unsent(token)
    const delivery = p.controls.holdMutation()
    await click(fresh)
    p.sent('Queue', newText, token, target)
    expect(delivery.count).toBe(1)
  })
}
