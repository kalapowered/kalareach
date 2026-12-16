import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { restore } from '../../src/mobile/model/lifecycle'
import { deviceStore, PROCESSING_KEY, SUBMISSIONS_KEY, writeRecord } from '../../src/mobile/model/store'
import * as terminal from '../../src/terminal/view'
import { SETTLE_MS } from '../../src/mobile/session/settle'

const id = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const note = 'Inspect the file.'
const message = 'Count the tables.'
const touch = { button: 0, pointerId: 34, pointerType: 'touch', isPrimary: true, clientX: 0, clientY: 0 }
const rows = () => restore(deviceStore(localStorage)).submissions
const field = () => screen.getByRole('textbox', { name: 'Message this session' })
type Surface = 'ios' | 'android'
type Action = 'Send' | 'Queue'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
  for (const key of ['kr.mobile.run', SUBMISSIONS_KEY, PROCESSING_KEY]) localStorage.removeItem(key)
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function click(el: HTMLElement) {
  fireEvent.click(el, { detail: 0 })
  await advance()
  await advance(SETTLE_MS + 1)
}

async function openEditor(surface: Surface, action: Action, timing?: 'before' | 'marker') {
  vi.useFakeTimers()
  const { controls, port } = fakeHost()
  const { records, pairedUploads, drafts } = controls
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  const route = () => ({
    sessionId: id, applicationInstanceId: records.sessionAgents(id).instances.instances[0].application_instance_id,
    agentBindingRevision: records.agentOf(id).binding.binding_revision
  })
  const offer = (operation: Action) => {
    records.bindPlugin(id, 'kalareach/codex')
    records.withoutCapability(id, operation === 'Queue' ? 'agent.prompt' : 'agent.prompt.queue')
    records.setCapability(id, operation === 'Queue' ? 'agent.prompt.queue' : 'agent.prompt', 'qualified_available')
  }
  offer(action)
  const original = route()
  const info = await port.sessionRead({ session_id: id })
  const file = await port.attachmentUpload('tables.csv', { sessionId: id, sessionEpoch: info.session.session_epoch })
  pairedUploads.keep(id, file)
  drafts.save({ id: null, expectedRevision: null, state: 'open', ...original, text: note, attachments: [file] })
  const submit = vi.spyOn(port, 'composerSubmit')
  const queue = vi.spyOn(port, 'composerQueue')
  const move = vi.spyOn(port, 'deviceDraftRetarget')
  const edit = vi.spyOn(port, 'draftSetText')
  const mount = async () => {
    render(<AppProvider port={port}><MobileApp surface={surface} storage={localStorage} /></AppProvider>)
    await advance()
    await click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
    await click(screen.getByRole('button', { name: /Session 1\b/ }))
    expect(field()).toHaveValue(note)
    expect(screen.getByTestId('m-upload')).toHaveTextContent('tables.csv')
  }
  await mount()
  controls.leaveNextSendUnconfirmed()
  const interrupted = controls.holdMutation()
  if (action === 'Queue') await click(screen.getByRole('button', { name: 'More ways to send' }))
  const initial = screen.getByRole('button', { name: action })
  expect(initial).toBeEnabled()
  await click(initial)
  expect(interrupted.count).toBe(1)
  const [prior] = rows()
  const files = structuredClone(pairedUploads.kept(id))
  expect(files.submittedActionId).toBeTruthy()
  expect(prior).toMatchObject({ actionId: null, text: note, shown: { files: true, queued: action === 'Queue' } })
  const oldOpening = controls.standings.tokenOf(id)
  cleanup()
  if (timing === 'before') {
    records.moveBinding(id)
    offer(action)
  }
  if (timing === 'marker') {
    localStorage.removeItem(SUBMISSIONS_KEY)
    // A readable marker alone has the ordinary retry. A failed lookup opens the separate editor.
    if (!files.submittedActionId) throw new Error('Missing marker')
    controls.failNextReceiptRead(files.submittedActionId)
  }
  await mount()
  const token = controls.standings.tokenOf(id)
  expect(token).toBeTruthy()
  expect(token).not.toBe(oldOpening)
  expect(controls.readActions).toContain(files.submittedActionId)
  await click(screen.getByRole('button', { name: 'Review earlier prompt' }))
  const sheet = within(screen.getByRole('dialog', { name: 'Review earlier prompt' }))
  const button = (name: string) => sheet.getByRole('button', { name })
  const editor = () => sheet.getByRole<HTMLTextAreaElement>('textbox', { name: 'New message' })
  const send = () => sheet.getByRole('button', { name: /^(Send|Queue) new message$/ })
  await click(button('Write a new message'))
  const area = editor()
  fireEvent.change(area, { target: { value: message } })
  area.setSelectionRange(2, 9, 'backward')
  await advance()
  expect(send()).toBeEnabled()
  expect(area).toHaveFocus()
  const kept = structuredClone([...drafts.all()])
  expect(kept).toMatchObject([{ ...original, text: note }])
  const conflict = () => {
    // A foreground refresh records the conflict once. Neither button may edit that record.
    const [old] = kept
    kept[0] = { ...old, state: 'conflicted', revision: String(BigInt(old.revision) + 1n),
      updatedAtMs: String(BigInt(old.updatedAtMs) + 1n) }
    expect(drafts.all()).toEqual(kept)
  }
  const retained = () => {
    expect(controls.standings.tokenOf(id)).toBe(token)
    expect(drafts.all()).toEqual(kept)
    if (timing !== 'marker') expect(rows()[0]).toEqual(prior)
    expect(pairedUploads.kept(id)).toEqual(files)
    expect(pairedUploads.ended).toEqual([])
    expect(edit).toHaveBeenCalledTimes(1)
    expect(move).not.toHaveBeenCalled()
    expect(interrupted.count).toBe(1)
    expect(controls.interrupts).toBe(0)
  }
  const unsent = () => {
    retained()
    expect(controls.submissions).toBe(1)
    expect(submit).toHaveBeenCalledTimes(action === 'Send' ? 1 : 0)
    expect(queue).toHaveBeenCalledTimes(action === 'Queue' ? 1 : 0)
    expect(rows()).toEqual(timing === 'marker' ? [] : [prior])
    expect(editor()).toHaveValue(message)
    expect(editor()).toHaveFocus()
    expect([editor().selectionStart, editor().selectionEnd, editor().selectionDirection]).toEqual([2, 9, 'backward'])
  }
  const change = async (kind: 'binding' | 'agent') => {
    if (kind === 'binding') records.moveBinding(id)
    else records.restartAgent(id)
    offer(action)
    await advance(AGENT_READ_CADENCE_MS + 1)
    await advance(SETTLE_MS + 1)
    const next = route()
    expect(next).not.toEqual(original)
    expect(sheet.getByRole('status')).toHaveTextContent('This session changed.')
    expect(send()).toBeDisabled()
    unsent()
    return next
  }
  const submitted = async (to: ReturnType<typeof route>, operation: Action = action) => {
    const delivery = controls.holdMutation()
    fireEvent.click(send(), { detail: 0 })
    fireEvent.click(send(), { detail: 0 })
    await advance()
    expect(delivery.count).toBe(1)
    const index = operation === action ? 1 : 0
    const [body, opening] = operation === 'Send' ? submit.mock.calls[index] : queue.mock.calls[index]
    expect(body).toEqual({
      target: { subject: { session_id: id, application_instance_id: to.applicationInstanceId },
        binding_revision: to.agentBindingRevision }, draft_id: null, text: message
    })
    expect(opening).toBe(token)
    if (operation === 'Send') {
      const sameSubmit = timing !== 'marker' && action === 'Send' &&
        to.applicationInstanceId === original.applicationInstanceId && to.agentBindingRevision === original.agentBindingRevision
      expect(submit.mock.calls[index][2]).toEqual(sameSubmit ? { action_id: files.submittedActionId, revision: '1' } : undefined)
    }
    expect(controls.submissions).toBe(2)
    expect(submit).toHaveBeenCalledTimes(Number(operation === 'Send') + Number(action === 'Send'))
    expect(queue).toHaveBeenCalledTimes(Number(operation === 'Queue') + Number(action === 'Queue'))
    expect(rows().at(-1)).toMatchObject({ sentTo: {
      applicationInstanceId: to.applicationInstanceId, agentBindingRevision: to.agentBindingRevision
    }, text: message, shown: { files: false, queued: operation === 'Queue' } })
    retained()
    await act(async () => { delivery.release() })
    await advance(1200)
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(field()).toHaveValue(note)
    expect(controls.submissions).toBe(2)
    retained()
  }
  return { submit, queue, mount, conflict, controls, port, sheet, original, button, change, editor, unsent, send, submitted, offer, route, retained }
}

for (const surface of ['ios', 'android'] as const) {
  for (const action of ['Send', 'Queue'] as const) {
    it(surface + ' keeps a held ' + action + ' from following a new agent', async () => {
      const p = await openEditor(surface, action)
      const held = p.send()
      fireEvent.pointerDown(held, touch)
      expect(held).toHaveAttribute('data-pressed', 'true')
      await p.change('agent')
      fireEvent.pointerUp(p.send(), touch)
      fireEvent.click(p.send(), { detail: 1 })
      fireEvent.click(p.send(), { detail: 0 })
      await advance(SETTLE_MS + 1)
      p.unsent()
      expect(p.send()).toBeDisabled()
    })

    it(surface + ' rejects an unavailable operation after a ' + action + ' target changes', async () => {
      const p = await openEditor(surface, action)
      await p.change('binding')
      p.controls.records.suspend(id, 'Checking the conversation')
      await advance(AGENT_READ_CADENCE_MS + 1)
      expect(p.sheet.queryByRole('button', { name: 'Move new message here' })?.hasAttribute('disabled') ?? true).toBe(true)
      expect(p.send()).toBeDisabled()
      p.unsent()
      p.controls.records.suspend(id, null)
      p.controls.setRights(['session.view', 'files.upload'])
      await advance(AGENT_READ_CADENCE_MS + 1)
      expect(p.sheet.queryByRole('button', { name: 'Move new message here' })?.hasAttribute('disabled') ?? true).toBe(true)
      expect(p.send()).toBeDisabled()
      p.unsent()
    })
  }
}

for (const surface of ['ios', 'android'] as const) {
  for (const action of ['Send', 'Queue'] as const) {
    for (const change of ['agent', 'binding'] as const) {
      it(surface + ' confirms only the separate ' + action + ' after a change of ' + change, async () => {
        const p = await openEditor(surface, action)
        const to = await p.change(change)
        const move = p.button('Move new message here')
        expect(move).toBeEnabled()
        const changeWords = change === 'binding' ? 'New conversation.' : 'New agent.'
        expect(move).toHaveAccessibleDescription(changeWords + ' ' + action + ' to Codex CLI')
        fireEvent.pointerDown(move, touch)
        p.unsent()
        fireEvent.pointerUp(move, touch)
        fireEvent.click(move, { detail: 1 })
        fireEvent.click(p.send(), { detail: 0 })
        await advance()
        p.unsent()
        await advance(SETTLE_MS + 1)
        expect(p.send()).toBeEnabled()
        expect(p.sheet.queryByRole('button', { name: 'Move new message here' })).toBeNull()
        p.unsent()
        await p.submitted(to)
      })
    }

    it(surface + ' requires another move if the ' + action + ' destination changes under the finger', async () => {
      const p = await openEditor(surface, action)
      const first = await p.change('agent')
      const move = p.button('Move new message here')
      fireEvent.pointerDown(move, touch)
      expect(move).toHaveAttribute('data-pressed', 'true')
      const second = await p.change('binding')
      expect(second.applicationInstanceId).toEqual(first.applicationInstanceId)
      expect(second.agentBindingRevision).not.toEqual(first.agentBindingRevision)
      fireEvent.pointerUp(p.button('Move new message here'), touch)
      fireEvent.click(p.button('Move new message here'), { detail: 1 })
      await advance(SETTLE_MS + 1)
      expect(p.send()).toBeDisabled()
      p.unsent()
      await click(p.button('Move new message here'))
      expect(p.send()).toBeEnabled()
      p.unsent()
      await p.submitted(second)
    })
  }
}

for (const surface of ['ios', 'android'] as const) {
  it(surface + ' refuses to move the message during a pending read', async () => {
    const p = await openEditor(surface, 'Send')
    await p.change('binding')
    const move = p.button('Move new message here')
    expect(move).toBeEnabled()
    fireEvent.pointerDown(move, touch)
    p.controls.readReceiptsAs('dispatching')
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
    p.conflict()
    await advance()
    const target = p.sheet.queryByRole('button', { name: 'Move new message here' })
    fireEvent.pointerUp(target ?? p.editor(), touch)
    if (target) fireEvent.click(target, { detail: 1 })
    await advance(SETTLE_MS + 1)
    expect(p.sheet.getByRole('status')).toHaveTextContent('The host is still processing the earlier prompt.')
    expect(p.send()).toBeDisabled()
    expect(p.sheet.queryByRole('button', { name: 'Move new message here' })?.hasAttribute('disabled') ?? true).toBe(true)
    p.unsent()
  })

  it(surface + ' preserves the old note when the accepted destination changes during a lookup', async () => {
    const p = await openEditor(surface, 'Send')
    await p.change('agent')
    await click(p.button('Move new message here'))
    expect(p.send()).toBeEnabled()
    const lookup = p.port.actionRead.bind(p.port)
    let release = () => {}
    const hold = new Promise<void>(resolve => { release = resolve })
    const read = vi.spyOn(p.port, 'actionRead').mockImplementationOnce(async (...args) => {
      const result = await lookup(...args)
      await hold
      return result
    })
    try {
      fireEvent.click(p.send(), { detail: 0 })
      await advance()
      expect(read).toHaveBeenCalledTimes(1)
      await p.change('binding')
    } finally {
      await act(async () => { release(); await hold })
    }
    await advance(SETTLE_MS + 1)
    expect(p.send()).toBeDisabled()
    p.unsent()
  })

  it(surface + ' cancels a destination press and keeps its own selection after Keep editing', async () => {
    const p = await openEditor(surface, 'Queue')
    await p.change('agent')
    const move = p.button('Move new message here')
    fireEvent.pointerDown(move, touch)
    fireEvent.pointerCancel(move, touch)
    fireEvent.pointerUp(move, touch)
    fireEvent.click(move, { detail: 1 })
    await advance(SETTLE_MS + 1)
    expect(p.send()).toBeDisabled()
    await click(p.button('Back to draft'))
    const alert = within(screen.getByRole('alertdialog', { name: 'Discard new message?' }))
    await click(alert.getByRole('button', { name: 'Keep editing' }))
    p.unsent()
    expect(p.button('Move new message here')).toBeEnabled()
    expect(p.send()).toBeDisabled()
  })
}

for (const surface of ['ios', 'android'] as const) {
  for (const action of ['Send', 'Queue'] as const) {
    it(surface + ' requires a separate choice when only ' + action + ' changes', async () => {
      const p = await openEditor(surface, action)
      const method = action === 'Send' ? 'Queue' : 'Send'
      p.offer(method)
      await advance(AGENT_READ_CADENCE_MS + 1)
      await advance(SETTLE_MS + 1)
      expect(p.route()).toEqual(p.original)
      expect(p.send()).toBeDisabled()
      expect(p.send()).toHaveTextContent(action + ' new message')
      const move = p.button('Move new message here')
      expect(move).toHaveAccessibleDescription(/Codex CLI/)
      expect(move).toHaveAccessibleDescription(new RegExp(method))
      expect(move).not.toHaveAccessibleDescription(new RegExp(p.original.applicationInstanceId))
      p.unsent()
      await click(move)
      expect(p.send()).toHaveTextContent(method + ' new message')
      expect(p.send()).toBeEnabled()
      p.unsent()
      await p.submitted(p.route(), method)
    })
  }

  it(surface + ' reviews a changed result before accepting a new destination', async () => {
    const p = await openEditor(surface, 'Send')
    const target = await p.change('agent')
    p.controls.readReceiptsAs('unknown')
    const read = p.port.actionRead.bind(p.port)
    vi.spyOn(p.port, 'actionRead').mockImplementationOnce(async (...args) => {
      const r = await read(...args)
      return { ...r, receipt: { ...r.receipt, revision: '2' } }
    })
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
    p.conflict()
    await advance(SETTLE_MS + 1)
    expect(p.sheet.queryByRole('button', { name: 'Move new message here' })).toBeNull()
    expect(p.send()).toBeDisabled()
    p.unsent()
    await click(p.button('Review result'))
    expect(p.send()).toBeDisabled()
    await click(p.button('Move new message here'))
    p.unsent()
    expect(p.send()).toBeEnabled()
    expect(p.route()).toEqual(target)
  })

  it(surface + ' cannot accept a changed destination after the opening loses access', async () => {
    const p = await openEditor(surface, 'Queue')
    await p.change('agent')
    const move = p.button('Move new message here')
    fireEvent.pointerDown(move, touch)
    p.controls.setRights(['session.view'])
    await advance()
    expect(p.send()).toBeDisabled()
    fireEvent.pointerUp(p.editor(), touch)
    p.controls.setRights(['session.view', 'files.upload', 'agent.prompt'])
    await advance(AGENT_READ_CADENCE_MS + 1)
    await advance(SETTLE_MS + 1)
    expect(p.send()).toBeDisabled()
    p.unsent()
    await click(p.button('Move new message here'))
    expect(p.send()).toBeEnabled()
    p.unsent()
  })
}

// Delay only the return to the live screen. All reads, dispatch and press guards stay in place.
function holdReturn() {
  const view = terminal.useTerminalView
  let release = () => {}
  const hold = new Promise<void>(resolve => { release = resolve })
  let waiting = false
  let refused = false
  let entered = 0
  vi.spyOn(terminal, 'useTerminalView').mockImplementation((...args) => {
    const result = view(...args)
    return { ...result, atLive: async <T,>(send: () => Promise<T>) => {
      if (waiting) {
        entered++
        await hold
        if (refused) {
          waiting = false
          throw Object.assign(new Error(terminal.LIVE_RETURN_FAILED_WORDS), {
            code: terminal.LIVE_RETURN_FAILED, retry: 'transient'
          })
        }
      }
      return await result.atLive(send)
    } }
  })
  return {
    block: () => { waiting = true }, count: () => entered, release,
    refuse: () => { refused = true; release() }
  }
}

for (const surface of ['ios', 'android'] as const) {
  for (const action of ['Send', 'Queue'] as const) {
    it(surface + ' keeps a moved ' + action + ' after the terminal refuses to return', async () => {
      const gate = holdReturn()
      const p = await openEditor(surface, action)
      const target = await p.change('agent')
      await click(p.button('Move new message here'))
      gate.block()
      fireEvent.click(p.send(), { detail: 0 })
      await advance()
      expect(gate.count()).toBe(1)
      p.unsent()
      await act(async () => { gate.refuse() })
      await advance()
      expect(screen.getAllByText(terminal.LIVE_RETURN_FAILED_WORDS).length).toBeGreaterThan(0)
      expect(p.send()).toBeEnabled()
      expect(p.send()).toHaveAccessibleDescription(action + ' to Codex CLI')
      p.unsent()
      await p.submitted(target)
      expect(gate.count()).toBe(1)
    })
  }
}

for (const surface of ['ios', 'android'] as const) {
  it(surface + ' writes a separate message after the original became conflicted', async () => {
    const p = await openEditor(surface, 'Send', 'before')
    expect(p.route()).not.toEqual(p.original)
    expect(p.send()).toBeEnabled()
    p.unsent()
    await p.submitted(p.route())
    expect(screen.getByRole('button', { name: 'Move draft here' })).toBeEnabled()
  })

  it(surface + ' sends without a quote when only the file marker survived', async () => {
    const p = await openEditor(surface, 'Send', 'marker')
    expect(rows()).toEqual([])
    p.unsent()
    await click(p.send())
    expect(p.send()).toBeDisabled()
    p.unsent()
    await click(p.button('Review result'))
    expect(p.send()).toBeEnabled()
    await p.submitted(p.original)
  })

  it(surface + ' keeps a missing agent label out of the confirmation', async () => {
    const p = await openEditor(surface, 'Queue')
    const offers = p.controls.hold('launchSurface')
    const target = await p.change('agent')
    expect(offers.count).toBeGreaterThan(0)
    expect(p.sheet.queryByRole('button', { name: 'Move new message here' })).toBeNull()
    p.controls.records.bindPlugin(id, 'unknown/plugin')
    await advance(AGENT_READ_CADENCE_MS + 1)
    await act(async () => { offers.release() })
    await advance()
    expect(p.sheet.queryByRole('button', { name: 'Move new message here' })).toBeNull()
    expect(screen.getByRole('dialog').textContent).not.toContain(target.applicationInstanceId)
    expect(p.send()).toBeDisabled()
    p.unsent()
  })
  it(surface + ' rejects a held Move after the first method returns', async () => {
    const p = await openEditor(surface, 'Queue')
    const target = await p.change('agent')
    const move = p.button('Move new message here')
    fireEvent.pointerDown(move, touch)
    p.offer('Send')
    await advance(AGENT_READ_CADENCE_MS + 1)
    expect(p.button('Move new message here')).toHaveAccessibleDescription('New agent. Send to Codex CLI')
    p.offer('Queue')
    await advance(AGENT_READ_CADENCE_MS + 1)
    expect(p.route()).toEqual(target)
    fireEvent.pointerUp(p.button('Move new message here'), touch)
    fireEvent.click(p.button('Move new message here'), { detail: 1 })
    await advance(SETTLE_MS + 1)
    p.unsent()
    expect(p.send()).toBeDisabled()
    await click(p.button('Move new message here'))
    expect(p.send()).toHaveAccessibleDescription('Queue to Codex CLI')
    await p.submitted(target)
  })

  it(surface + ' keeps the accepted text while the live screen waits for a new binding', async () => {
    const gate = holdReturn()
    const p = await openEditor(surface, 'Send')
    await p.change('agent')
    await click(p.button('Move new message here'))
    gate.block()
    try {
      fireEvent.click(p.send(), { detail: 0 })
      await advance()
      expect(gate.count()).toBe(1)
      p.unsent()
      await p.change('binding')
    } finally {
      await act(async () => { gate.release() })
    }
    await advance()
    p.unsent()
    expect(p.send()).toBeDisabled()
    expect(p.button('Move new message here')).toHaveAccessibleDescription('New conversation. Send to Codex CLI')
  })

  it(surface + ' refuses the original press after an edit and undo during the live return', async () => {
    const gate = holdReturn()
    const p = await openEditor(surface, 'Queue')
    await p.change('binding')
    await click(p.button('Move new message here'))
    gate.block()
    try {
      fireEvent.click(p.send(), { detail: 0 })
      await advance()
      expect(gate.count()).toBe(1)
      fireEvent.change(p.editor(), { target: { value: message + ' Later.' } })
      fireEvent.change(p.editor(), { target: { value: message } })
      p.editor().setSelectionRange(2, 9, 'backward')
    } finally {
      await act(async () => { gate.release() })
    }
    await advance()
    p.unsent()
    expect(p.send()).toBeEnabled()
  })

  it(surface + ' drops the separate destination and text at the next opening', async () => {
    const p = await openEditor(surface, 'Send')
    await p.change('binding')
    await click(p.button('Move new message here'))
    const old = p.controls.standings.tokenOf(id)
    const prior = p.send()
    fireEvent.pointerDown(prior, touch)
    cleanup()
    await p.mount()
    expect(p.controls.standings.tokenOf(id)).not.toEqual(old)
    expect(screen.queryByRole('dialog')).toBeNull()
    fireEvent.pointerUp(prior, touch)
    fireEvent.click(prior, { detail: 0 })
    await advance(SETTLE_MS + 1)
    expect(p.controls.submissions).toBe(1)
    expect(field()).toHaveValue(note)
    await click(screen.getByRole('button', { name: 'Review earlier prompt' }))
    await click(screen.getByRole('button', { name: 'Write a new message' }))
    expect(screen.getByRole('textbox', { name: 'New message' })).toHaveValue('')
    expect(screen.getByRole('button', { name: 'Send new message' })).toBeDisabled()
  })

  it(surface + ' retains the text after the host immediately refuses a moved message', async () => {
    const p = await openEditor(surface, 'Send')
    const target = await p.change('binding')
    await click(p.button('Move new message here'))
    // A newer binding is already at the host but the next phone poll has not run.
    p.controls.records.moveBinding(id)
    await click(p.send())
    await advance(600)
    expect(p.submit).toHaveBeenCalledTimes(2)
    expect(p.submit.mock.calls[1][0].target.binding_revision).toEqual(target.agentBindingRevision)
    expect(p.submit.mock.calls[1][2]).toBeUndefined()
    const copy = screen.getByText(message).closest('[data-own]')
    expect(copy).toHaveAttribute('data-phase', 'refused')
    expect(copy).toHaveTextContent('Not sent.')
    expect(field()).toHaveValue(note)
    p.retained()
  })

  it(surface + ' retains the text after a late refusal of the moved Queue', async () => {
    const p = await openEditor(surface, 'Queue')
    await p.change('agent')
    await click(p.button('Move new message here'))
    let release = () => {}
    const held = new Promise<void>(resolve => { release = resolve })
    p.queue.mockImplementationOnce(async () => {
      await held
      throw new Error('The host refused this message.')
    })
    try {
      await click(p.send())
      expect(p.queue).toHaveBeenCalledTimes(2)
      expect(screen.queryByRole('dialog')).toBeNull()
      p.retained()
    } finally {
      await act(async () => { release(); await held })
    }
    await advance(600)
    expect(p.queue).toHaveBeenCalledTimes(2)
    const copy = screen.getByText(message).closest('[data-own]')
    expect(copy).toHaveAttribute('data-phase', 'refused')
    expect(copy).toHaveTextContent('Not sent.')
    expect(field()).toHaveValue(note)
    p.retained()
  })
}

for (const surface of ['ios', 'android'] as const) {
  it(surface + ' waits for a fresh agent read after rights disappear and return together', async () => {
    const p = await openEditor(surface, 'Send')
    const target = await p.change('agent')
    await click(p.button('Move new message here'))
    const held = p.send()
    fireEvent.pointerDown(held, touch)
    expect(held).toHaveAttribute('data-pressed', 'true')
    const reads = p.controls.hold('sessionAgents')
    try {
      await act(async () => {
        p.controls.setRights(['session.view'])
        p.controls.setRights(['session.view', 'agent.prompt', 'files.upload'])
      })
      await advance()
      expect(reads.count).toBeGreaterThan(0)
      expect(p.send()).toBeDisabled()
      expect(p.sheet.queryByRole('button', { name: 'Move new message here' })).toBeNull()
      p.unsent()
    } finally {
      await act(async () => { reads.release() })
    }
    await advance(AGENT_READ_CADENCE_MS + 1)
    fireEvent.pointerUp(p.send(), touch)
    fireEvent.click(p.send(), { detail: 1 })
    await advance(SETTLE_MS + 1)
    p.unsent()
    expect(p.send()).toBeEnabled()
    await p.submitted(target)
  })

  it(surface + ' reviews a failed lookup before moving the text', async () => {
    const p = await openEditor(surface, 'Send')
    await p.change('agent')
    vi.spyOn(p.port, 'actionRead').mockRejectedValue(new Error('Lookup unavailable'))
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
    await advance(SETTLE_MS + 1)
    p.conflict()
    expect(p.sheet.queryByRole('button', { name: 'Move new message here' })).toBeNull()
    expect(p.send()).toBeDisabled()
    p.unsent()
    fireEvent.click(p.button('Review result'), { detail: 0 })
    await advance()
    const move = p.button('Move new message here')
    expect(move).toBeDisabled()
    fireEvent.click(move, { detail: 0 })
    await advance(SETTLE_MS + 1)
    expect(p.send()).toBeDisabled()
    p.unsent()
    await click(p.button('Move new message here'))
    expect(p.send()).toBeEnabled()
    p.unsent()
  })
}

for (const surface of ['ios', 'android'] as const) {
  it(surface + ' keeps an independent Queue target when the empty original follows a restart', async () => {
    vi.useFakeTimers()
    const { controls, port } = fakeHost()
    const { records } = controls
    controls.reachAsPhone({ rights: ['session.view', 'agent.prompt'] })
    const offer = () => {
      records.bindPlugin(id, 'kalareach/codex')
      records.withoutCapability(id, 'agent.prompt')
      records.setCapability(id, 'agent.prompt.queue', 'qualified_available')
      return {
        subject: { session_id: id, application_instance_id: records.sessionAgents(id).instances.instances[0].application_instance_id },
        binding_revision: records.agentOf(id).binding.binding_revision
      }
    }
    const target = offer()
    const opening = 'bc611b42-3e3f-4c81-81e7-a256ecc02ca6'
    await port.openSession({ sessionId: id, grantId: null, opening })
    controls.holdSendsAsReceived()
    const reply = await port.composerQueue({ target, draft_id: null, text: note }, opening)
    await port.leaveSession(id, opening)
    expect(reply.action_id).toBeTruthy()
    localStorage.setItem('kr.mobile.run', '1')
    const prior = {
      localId: 'local:' + id + ':e19d83cb-05af-4999-a438-dd9b1d8963a1',
      actionId: reply.action_id, label: note, text: note, state: 'unknown', createdAtMs: 0, error: null, opening, grantId: null,
      sentTo: { applicationInstanceId: target.subject.application_instance_id, agentBindingRevision: target.binding_revision },
      shown: { after: null, files: false, queued: true }, composerAction: 'queue', revision: '1'
    }
    expect(writeRecord(deviceStore(localStorage), SUBMISSIONS_KEY, [prior])).toBe(true)
    controls.readReceiptsAs('unknown', 'unknown', 'unknown')
    const queue = vi.spyOn(port, 'composerQueue')
    const submit = vi.spyOn(port, 'composerSubmit')
    render(<AppProvider port={port}><MobileApp surface={surface} storage={localStorage} /></AppProvider>)
    await advance()
    const button = (name: string) => screen.getByRole('button', { name })
    await click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
    await click(screen.getByRole('button', { name: /Session 1\b/ }))
    expect(field()).toHaveValue('')
    await click(button('Review earlier prompt'))
    await click(button('Write a new message'))
    const editor = screen.getByRole('textbox', { name: 'New message' })
    fireEvent.change(editor, { target: { value: message } })
    const send = button('Queue new message')
    expect(send).toBeEnabled()
    records.restartAgent(id)
    const next = offer()
    await advance(AGENT_READ_CADENCE_MS + 1)
    await advance(SETTLE_MS + 1)
    expect(next).not.toEqual(target)
    expect(send).toBeDisabled()
    await click(button('Move new message here'))
    expect(send).toBeEnabled()
    expect(queue).not.toHaveBeenCalled()
    const delivery = controls.holdMutation()
    await click(send)
    expect(delivery.count).toBe(1)
    expect(queue).toHaveBeenCalledTimes(1)
    expect(queue.mock.calls[0][0]).toEqual({ target: next, text: message, draft_id: null })
    expect(submit).not.toHaveBeenCalled()
    expect(rows()[0]).toMatchObject(prior)
    expect(controls.drafts.all()).toEqual([])
    expect(controls.pairedUploads.ended).toEqual([])
    expect(field()).toHaveValue('')
  })
}

for (const surface of ['ios', 'android'] as const) {
  it(surface + ' never uses an old method held on screen by another finger', async () => {
    const p = await openEditor(surface, 'Send')
    p.offer('Queue')
    await advance(AGENT_READ_CADENCE_MS + 1)
    await advance(SETTLE_MS + 1)
    const move = p.button('Move new message here')
    const other = { ...touch, pointerId: 35, isPrimary: false }
    fireEvent.pointerDown(move, touch)
    fireEvent.pointerDown(p.editor(), other)
    fireEvent.pointerUp(move, touch)
    fireEvent.click(move, { detail: 1 })
    expect(move).toBeInTheDocument()
    p.offer('Send')
    await advance(AGENT_READ_CADENCE_MS + 1)
    expect(p.send()).toBeDisabled()
    fireEvent.click(p.send(), { detail: 0 })
    await advance()
    p.unsent()
    fireEvent.pointerCancel(p.editor(), other)
    await advance(SETTLE_MS + 1)
    expect(p.send()).toBeDisabled()
    const back = p.button('Move new message here')
    expect(back).toHaveAccessibleDescription('Method changed. Send to Codex CLI')
    await advance(SETTLE_MS + 1)
    p.unsent()
    expect(back).toBeEnabled()
    await click(back)
    expect(p.send()).toBeEnabled()
    const lookup = vi.spyOn(p.port, 'actionRead')
    await p.submitted(p.original)
    expect(lookup.mock.calls[0][0].action_id).toBe(p.controls.readActions[0])
    expect(lookup.mock.calls[0][1]).toBe(p.controls.standings.tokenOf(id))
    expect(lookup.mock.invocationCallOrder[0]).toBeLessThan(p.submit.mock.invocationCallOrder[1])
  })
}

for (const surface of ['ios', 'android'] as const) {
  it(surface + ' preserves focus but not a held Enter while the next agent name loads', async () => {
    const p = await openEditor(surface, 'Send')
    await p.change('binding')
    const move = p.button('Move new message here')
    const labels = p.controls.hold('launchSurface')
    await act(async () => { move.focus() })
    expect(move).toHaveFocus()
    fireEvent.keyDown(move, { key: 'Enter' })
    expect(move).toHaveAttribute('data-pressed', 'true')
    try {
      p.controls.records.restartAgent(id)
      p.offer('Queue')
      p.controls.records.bindPlugin(id, 'kalareach/claude-code')
      await advance(AGENT_READ_CADENCE_MS + 1)
      expect(labels.count).toBeGreaterThan(0)
      expect(p.send()).toBeDisabled()
      expect(move).toHaveFocus()
      expect(move).toHaveAttribute('aria-disabled', 'true')
      expect(screen.getByRole('dialog')).not.toHaveTextContent('Codex CLI')
      fireEvent.click(move, { detail: 0 })
      expect(p.controls.submissions).toBe(1)
    } finally {
      await act(async () => { labels.release() })
    }
    await advance()
    expect(move).toHaveFocus()
    expect(move).toHaveAccessibleDescription('New agent. Queue to Claude Code')
    fireEvent.keyUp(move, { key: 'Enter' })
    await advance(SETTLE_MS + 1)
    expect(move).toHaveFocus()
    expect(p.send()).toBeDisabled()
    expect(p.controls.submissions).toBe(1)
    fireEvent.keyDown(move, { key: 'Enter' })
    fireEvent.keyUp(move, { key: 'Enter' })
    await advance(SETTLE_MS + 1)
    expect(p.send()).toBeEnabled()
    p.unsent()
    await p.submitted(p.route(), 'Queue')
  })
}

for (const surface of ['ios', 'android'] as const) {
  it(surface + ' cannot use a delayed send after another route was confirmed', async () => {
    const gate = holdReturn()
    const p = await openEditor(surface, 'Send')
    await p.change('agent')
    await click(p.button('Move new message here'))
    gate.block()
    try {
      fireEvent.click(p.send(), { detail: 0 })
      await advance()
      expect(gate.count()).toBe(1)
      await p.change('binding')
      p.offer('Queue')
      await advance(AGENT_READ_CADENCE_MS + 1)
      await advance(SETTLE_MS + 1)
      expect(p.button('Move new message here')).toHaveAccessibleDescription('New conversation. Queue to Codex CLI')
      await click(p.button('Move new message here'))
      expect(p.send()).toHaveTextContent('Queue new message')
      expect(p.send()).toBeEnabled()
      p.unsent()
    } finally {
      await act(async () => { gate.release() })
    }
    await advance(SETTLE_MS + 1)
    expect(p.send()).toHaveAccessibleDescription('Queue to Codex CLI')
    expect(p.send()).toBeEnabled()
    p.unsent()
    await p.submitted(p.route(), 'Queue')
  })
}

type ReviewInput = 'touch' | 'Enter'
type ReviewMoment = 'before Move' | 'after Move'

async function changedResult(surface: Surface, action: Action, moment: ReviewMoment) {
  const p = await openEditor(surface, action)
  if (moment === 'after Move') {
    await p.change('binding')
    await click(p.button('Move new message here'))
    expect(p.send()).toBeEnabled()
  }
  const read = p.port.actionRead.bind(p.port)
  vi.spyOn(p.port, 'actionRead').mockImplementation(async (...args) => {
    const response = await read(...args)
    return { ...response, receipt: { ...response.receipt, revision: '2' } }
  })
  const previous = p.controls.readActions.length
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
  await advance(SETTLE_MS + 1)
  if (moment === 'after Move') p.conflict()
  expect(p.controls.readActions.length).toBeGreaterThan(previous)
  expect(p.send()).toBeDisabled()
  p.unsent()
  const review = p.button('Review result')
  expect(review).toBeEnabled()
  return { ...p, review }
}

function beginReviewPress(button: HTMLElement, input: ReviewInput, pointerId: number) {
  if (input === 'Enter') {
    act(() => { button.focus() })
    fireEvent.keyDown(button, { key: 'Enter' })
    return () => { fireEvent.keyUp(button, { key: 'Enter' }) }
  }
  const point = { ...touch, pointerId }
  const finger = { identifier: pointerId, target: button, clientX: point.clientX, clientY: point.clientY }
  fireEvent.pointerDown(button, point)
  fireEvent.touchStart(button, { touches: [finger], changedTouches: [finger] })
  return () => {
    fireEvent.pointerUp(button, point)
    fireEvent.touchEnd(button, { touches: [], changedTouches: [finger] })
    fireEvent.click(button, { detail: 1 })
  }
}

for (const surface of ['ios', 'android'] as const) {
  for (const action of ['Send', 'Queue'] as const) {
    for (const moment of ['before Move', 'after Move'] as const) {
      for (const input of ['touch', 'Enter'] as const) {
        const situation = surface + ' ' + action + ' ' + moment + ' by ' + input

        it('rejects a second press at Review result until a fresh press after 500 ms, ' + situation, async () => {
          const p = await changedResult(surface, action, moment)
          const target = p.route()
          const delivery = p.controls.holdMutation()
          const calls = p.controls.readActions.length
          const review = beginReviewPress(p.review, input, 41)
          expect(p.review).toHaveAttribute('data-pressed', 'true')
          review()
          await advance(1)
          expect(p.sheet.queryByRole('button', { name: 'Review result' })).toBeNull()
          // jsdom has no layout. Deliver a second press to the action that replaces Review.
          const repeat = beginReviewPress(p.send(), input, 42)
          repeat()
          await advance(498)
          expect(p.controls.submissions).toBe(1)
          expect(delivery.count).toBe(0)
          expect(p.controls.readActions).toHaveLength(calls)
          expect(p.send()).toBeDisabled()
          p.unsent()
          const held = beginReviewPress(p.send(), input, 43)
          await advance(2)
          expect(p.send()).toBeEnabled()
          held()
          await advance()
          expect(p.controls.submissions).toBe(1)
          expect(delivery.count).toBe(0)
          const fresh = beginReviewPress(p.send(), input, 44)
          fresh()
          await advance()
          expect(delivery.count).toBe(1)
          expect(p.controls.submissions).toBe(2)
          const press = action === 'Send' ? p.submit : p.queue
          expect(press).toHaveBeenCalledTimes(2)
          expect(press.mock.calls[1][0]).toMatchObject({
            draft_id: null, text: message, target: {
              subject: { session_id: id, application_instance_id: target.applicationInstanceId },
              binding_revision: target.agentBindingRevision
            }
          })
          p.retained()
          await act(async () => { delivery.release() })
          await advance(1200)
          expect(p.controls.submissions).toBe(2)
          p.retained()
        })

        it('retains Review result focus and cancels the old press during a delayed label, ' + situation, async () => {
          const p = await changedResult(surface, action, moment)
          const labels = p.controls.hold('launchSurface')
          const review = p.review
          const blurred = vi.fn()
          act(() => { review.focus() })
          review.addEventListener('blur', blurred)
          const release = beginReviewPress(review, input, 51)
          expect(review).toHaveAttribute('data-pressed', 'true')
          try {
            p.controls.records.restartAgent(id)
            p.offer(action)
            p.controls.records.bindPlugin(id, 'kalareach/claude-code')
            await advance(AGENT_READ_CADENCE_MS + 1)
            expect(labels.count).toBeGreaterThan(0)
            expect(review).toHaveFocus()
            expect(p.button('Review result')).toBe(review)
            expect(review).toHaveAttribute('aria-disabled', 'true')
            expect(p.send()).toBeDisabled()
            expect(p.sheet.queryByRole('button', { name: 'Move new message here' })).toBeNull()
            fireEvent.click(review, { detail: 0 })
            expect(p.controls.submissions).toBe(1)
          } finally {
            await act(async () => { labels.release() })
          }
          await advance()
          expect(review).toHaveFocus()
          expect(review).not.toHaveAttribute('aria-disabled', 'true')
          release()
          await advance(SETTLE_MS + 1)
          expect(blurred).not.toHaveBeenCalled()
          expect(p.button('Review result')).toBe(review)
          expect(review).toHaveFocus()
          expect(p.sheet.queryByRole('button', { name: 'Move new message here' })).toBeNull()
          expect(p.send()).toBeDisabled()
          expect(p.controls.submissions).toBe(1)
          const fresh = beginReviewPress(review, input, 52)
          fresh()
          await advance(SETTLE_MS + 1)
          p.unsent()
          const move = p.button('Move new message here')
          await advance(SETTLE_MS + 1)
          expect(move).toHaveAccessibleDescription('New agent. ' + action + ' to Claude Code')
          expect(p.send()).toBeDisabled()
          await click(move)
          expect(p.send()).toBeEnabled()
          p.unsent()
          await p.submitted(p.route())
        })
      }
    }
  }
}

for (const surface of ['ios', 'android'] as const) {
  for (const action of ['Send', 'Queue'] as const) {
    for (const kind of ['restart', 'binding'] as const) {
      it(surface + ' protects the old ' + action + ' position after another ' + kind, async () => {
        const p = await openEditor(surface, action)
        const first = await p.change('binding')
        await click(p.button('Move new message here'))
        expect(p.send()).toBeEnabled()
        expect(p.send()).toHaveAccessibleDescription(action + ' to Codex CLI')
        if (kind === 'restart') p.controls.records.restartAgent(id)
        else p.controls.records.moveBinding(id)
        p.offer(action)
        // Release the read at this exact instant. A poll partway through a longer advance
        // can otherwise finish the whole settle interval before the tap.
        const agent = p.controls.hold('sessionAgents')
        await advance(AGENT_READ_CADENCE_MS + 1)
        expect(agent.count).toBeGreaterThan(0)
        await act(async () => { agent.release() })
        await advance()
        const next = p.route()
        expect(next).not.toEqual(first)
        const move = p.button('Move new message here')
        const changed = kind === 'restart' ? 'New agent.' : 'New conversation.'
        expect(move).toHaveAccessibleDescription(changed + ' ' + action + ' to Codex CLI')
        expect(p.send()).toBeDisabled()
        fireEvent.click(move, { detail: 0 })
        await advance(1)
        expect(p.button('Move new message here')).toBe(move)
        expect(move).toBeDisabled()
        p.unsent()
        await advance(SETTLE_MS - 2)
        expect(move).toBeDisabled()
        fireEvent.pointerDown(move, touch)
        await advance(2)
        expect(move).toBeEnabled()
        fireEvent.pointerUp(move, touch)
        fireEvent.click(move, { detail: 1 })
        await advance()
        expect(p.button('Move new message here')).toBe(move)
        expect(p.send()).toBeDisabled()
        p.unsent()
        await click(move)
        expect(p.send()).toBeEnabled()
        p.unsent()
        await p.submitted(next)
      })
    }

    it(surface + ' restarts the ' + action + ' delay if another offer arrives before 500 ms', async () => {
      const p = await openEditor(surface, action)
      await p.change('binding')
      fireEvent.click(p.button('Move new message here'), { detail: 0 })
      await advance()
      expect(p.send()).toBeDisabled()
      await advance(250)
      p.controls.records.restartAgent(id)
      p.offer(action)
      await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
      await advance()
      p.conflict()
      const offer = p.button('Move new message here')
      expect(offer).toHaveAccessibleDescription('New agent. ' + action + ' to Codex CLI')
      expect(offer).toBeDisabled()
      await advance(251)
      expect(offer).toBeDisabled()
      fireEvent.click(offer, { detail: 0 })
      await advance(248)
      expect(offer).toBeDisabled()
      expect(p.send()).toBeDisabled()
      await advance(2)
      expect(offer).toBeEnabled()
      p.unsent()
      await click(offer)
      expect(p.send()).toBeEnabled()
      p.unsent()
      await p.submitted(p.route())
    })
  }
}

for (const surface of ['ios', 'android'] as const) {
  for (const kind of ['agent', 'binding'] as const) {
    it(surface + ' clears the accepted package name after a new ' + kind + ' has no offer', async () => {
      const p = await openEditor(surface, 'Send')
      const read = vi.spyOn(p.port, 'launchSurface')
      const first = await p.change('binding')
      await click(p.button('Move new message here'))
      expect(p.send()).toHaveAccessibleDescription('Send to Codex CLI')
      expect(p.send()).toBeEnabled()
      expect(read).toHaveBeenCalledTimes(1)
      p.controls.offerAgents(0)
      const next = await p.change(kind)
      expect(next).not.toEqual(first)
      expect(p.sheet.queryByRole('button', { name: 'Move new message here' })).toBeNull()
      expect(screen.getByRole('dialog')).not.toHaveTextContent('Codex CLI')
      expect(read).toHaveBeenCalledTimes(2)
      p.controls.offerAgents(2)
      await advance(2 * AGENT_READ_CADENCE_MS + 1)
      expect(read).toHaveBeenCalledTimes(2)
      expect(p.send()).toBeDisabled()
      p.unsent()
      const restored = await p.change(kind)
      expect(restored).not.toEqual(next)
      expect(read).toHaveBeenCalledTimes(3)
      await click(p.button('Move new message here'))
      expect(p.send()).toBeEnabled()
      await p.submitted(restored)
    })

    it(surface + ' keeps focus across a delayed same-package label for another ' + kind, async () => {
      const p = await openEditor(surface, 'Queue')
      const first = await p.change('binding')
      const move = p.button('Move new message here')
      const labels = p.controls.hold('launchSurface')
      await act(async () => { move.focus() })
      fireEvent.keyDown(move, { key: 'Enter' })
      expect(move).toHaveAttribute('data-pressed', 'true')
      try {
        if (kind === 'agent') p.controls.records.restartAgent(id)
        else p.controls.records.moveBinding(id)
        p.offer('Queue')
        await advance(AGENT_READ_CADENCE_MS + 1)
        expect(p.route()).not.toEqual(first)
        expect(labels.count).toBe(1)
        expect(move).toHaveFocus()
        expect(move).toHaveAttribute('aria-disabled', 'true')
        expect(screen.getByRole('dialog')).not.toHaveTextContent('Codex CLI')
        fireEvent.click(move, { detail: 0 })
        expect(p.send()).toBeDisabled()
        expect(p.controls.submissions).toBe(1)
      } finally {
        await act(async () => { labels.release() })
      }
      await advance()
      expect(move).toHaveAccessibleDescription(/Queue to Codex CLI/)
      expect(move).toHaveFocus()
      await advance(SETTLE_MS - 1)
      expect(move).toHaveAttribute('aria-disabled', 'true')
      fireEvent.click(move, { detail: 0 })
      await advance(2)
      expect(move).not.toHaveAttribute('aria-disabled', 'true')
      fireEvent.keyUp(move, { key: 'Enter' })
      await advance()
      expect(move).toHaveFocus()
      expect(p.send()).toBeDisabled()
      fireEvent.keyDown(move, { key: 'Enter' })
      fireEvent.keyUp(move, { key: 'Enter' })
      await advance(SETTLE_MS + 1)
      p.unsent()
      expect(p.send()).toBeEnabled()
      await p.submitted(p.route())
    })

    it(surface + ' ignores a late package name after the next ' + kind + ' lost its offer', async () => {
      const p = await openEditor(surface, 'Send')
      const labels = p.controls.hold('launchSurface')
      try {
        const first = await p.change('binding')
        expect(labels.count).toBe(1)
        p.controls.offerAgents(0)
        const next = await p.change(kind)
        expect(next).not.toEqual(first)
        expect(labels.count).toBe(2)
        await act(async () => { labels.answer(1) })
        await act(async () => { labels.answer(0) })
      } finally {
        await act(async () => { labels.release() })
      }
      await advance(SETTLE_MS + 1)
      expect(p.sheet.queryByRole('button', { name: 'Move new message here' })).toBeNull()
      expect(screen.getByRole('dialog')).not.toHaveTextContent('Codex CLI')
      expect(p.send()).toBeDisabled()
      p.unsent()
    })
  }
}
