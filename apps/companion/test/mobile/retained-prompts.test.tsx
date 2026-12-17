import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createRef, useImperativeHandle, type Ref } from 'react'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { restore } from '../../src/mobile/model/lifecycle'
import { deviceStore, readRecord, SUBMISSIONS_KEY } from '../../src/mobile/model/store'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import type { Submission } from '../../src/model/receipts'
import { openRow } from './open-row'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const opening = 'bc611b42-3e3f-4c81-81e7-a256ecc02ca6'
const localId = 'local:' + session + ':e19d83cb-05af-4999-a438-dd9b1d8963af'
const note = 'Compare the two totals.'
const file = {
  transfer_id: '3a10867c-0de8-4617-b16a-fe8f8d652119', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
  session_id: session, original_file_name: 'totals.pdf', byte_len: '312', content_digest: 'c'.repeat(43),
  declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
  published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
}
const warning = 'The earlier prompt is unconfirmed. Sending again could run it twice.'
const reviewNote = 'The host applied the earlier prompt. Check the saved text before sending it again.'
const field = () => screen.getByRole('textbox', { name: 'Message this session' })
const button = (name: string) => screen.getByRole('button', { name })
const retry = () => screen.queryByRole('button', { name: 'I checked; send anyway' })
const timeout = { timeout: 3200 }
type Outcome = 'applied' | 'refused' | 'unknown'
type Stores = Pick<ReturnType<typeof useApp>, 'drafts' | 'uploads'>

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem('kr.mobile.run')
})

function Probe({ stores }: { stores: Ref<Stores> }) {
  const { drafts, uploads } = useApp()
  useImperativeHandle(stores, () => ({ drafts, uploads }), [drafts, uploads])
  return null
}

function persisted() {
  const record = readRecord<Submission[]>(deviceStore(localStorage), SUBMISSIONS_KEY)
  if (record.kind !== 'read') throw new Error('Missing submission record')
  return record.value
}

function pause() {
  let release = () => {}
  const wait = new Promise<void>(resolve => { release = resolve })
  return { wait, release }
}

function phone(withFile: boolean) {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  const sentTo = {
    applicationInstanceId: controls.records.sessionAgents(session).instances.instances[0].application_instance_id,
    agentBindingRevision: controls.records.agentOf(session).binding.binding_revision
  }
  const files = controls.pairedUploads
  if (withFile) files.keep(session, file)
  const { draft } = controls.drafts.save({
    id: null, expectedRevision: null, sessionId: session, ...sentTo, text: note,
    attachments: withFile ? [file] : [], state: 'open'
  })
  const mount = async (beforeFiles?: (view: Stores) => Promise<void>) => {
    const stores = createRef<Stores>()
    const person = userEvent.setup()
    render(<AppProvider port={port} uploadPollMs={10}>
      <Probe stores={stores} />
      <MobileApp surface="ios" storage={localStorage} />
    </AppProvider>)
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    const view = stores.current
    if (!view) throw new Error('No current phone stores')
    await beforeFiles?.(view)
    await waitFor(() => expect(view.uploads.ready(session)).toBe(true), timeout)
    await view.drafts.settled()
    return { person, ...view }
  }
  return { controls, port, files, mount, sentTo, draft }
}

type Phone = ReturnType<typeof phone>

// Prime the worker's receipt table before opening the current UI. The v1 file had no marker.
async function released(p: Phone, withFile: boolean, identified: boolean) {
  const { port, controls, files, draft, sentTo } = p
  const target = {
    subject: { session_id: session, application_instance_id: sentTo.applicationInstanceId },
    binding_revision: sentTo.agentBindingRevision
  }
  const held = withFile ? files.setText(session, note) : null
  let actionId: string | null = null
  if (identified) {
    await port.openSession({ sessionId: session, grantId: null, opening })
    controls.holdSendsAsReceived()
    if (held) {
      const expected = { draftId: held.draftId, revision: held.revision, transferIds: [file.transfer_id] }
      const request = { target, draft_id: held.draftId, expected, localId, text: null }
      actionId = (await port.composerQueue(request, opening)).action_id
      if (actionId) files.settlePrompt(session, actionId, false)
    } else {
      actionId = (await port.composerSubmit({ target, draft_id: null, text: note }, opening)).action_id
    }
    if (!actionId) throw new Error('Expected a worker receipt')
    await port.leaveSession(session, opening)
  }
  expect(files.delivery(session)).toBeUndefined()
  // 623d3877 wrote the same envelope for inline and draft prompts. A queued press can
  // already name the saved draft when the process stops before its first answer.
  const row = {
    localId, actionId, label: note, text: note, state: identified ? 'sent' : 'queued',
    createdAtMs: 1720092091123, error: null, sentTo, opening, grantId: null,
    storedDraftId: draft.id, ...(identified && { revision: '1' })
  }
  localStorage.setItem('kr.mobile.run', '1')
  localStorage.setItem('kr.mobile.submissions', JSON.stringify({ version: 1, value: [row] }))
  expect(persisted()).toEqual([row])
  expect(persisted()[0]).not.toHaveProperty('shown')
  expect(persisted()[0]).not.toHaveProperty('pairedDraft')
  const restored = { ...row, state: 'unknown', createdAtMs: 0 }
  expect(restore(deviceStore(localStorage)).submissions).toEqual([restored])
  return { actionId, restored }
}

function observe(p: Phone, afterFiles?: Promise<void>) {
  const { controls, port, files } = p
  const initial = controls.submissions
  const submit = vi.spyOn(port, 'composerSubmit')
  const queue = vi.spyOn(port, 'composerQueue')
  const edit = vi.spyOn(port, 'draftSetText')
  const end = vi.spyOn(port, 'draftEnd')
  const discard = vi.spyOn(port, 'deviceDraftDiscard')
  const settle = vi.spyOn(files, 'settlePrompt')
  const capture = vi.spyOn(files, 'capturePrompt')
  const script = new Map<string, Outcome>()
  const trace: { id: string; paired: boolean; answer: string; method?: string; revision?: string }[] = []
  const lookup = port.actionRead.bind(port)
  const read = vi.spyOn(port, 'actionRead').mockImplementation(async (...args) => {
    const id = args[0].action_id
    const paired = args[2] === 'pairedDraft'
    // A failed proof must not consume the next scripted worker reply.
    const outcome = script.get(id)
    if (outcome && (!paired || files.delivery(session)?.actionId === id)) controls.readReceiptsAs(outcome)
    try {
      if (!paired && afterFiles) await afterFiles
      const result = await lookup(...args)
      const { state, method, revision } = result.receipt
      trace.push({ id, paired, answer: state, method, revision })
      return result
    } catch (failure) {
      const absent = typeof failure === 'object' && failure !== null && 'code' in failure &&
        failure.code === 'OUTCOME_UNKNOWN' && 'noPairedProof' in failure && failure.noPairedProof === true
      trace.push({ id, paired, answer: absent ? 'noPairedProof' : 'failed' })
      throw failure
    }
  })
  const effects = (count: number, filePresses: number) => {
    expect(controls.submissions - initial).toBe(count)
    expect(submit).toHaveBeenCalledTimes(count)
    expect(queue).not.toHaveBeenCalled()
    expect(edit).toHaveBeenCalledTimes(filePresses)
    expect(capture).toHaveBeenCalledTimes(filePresses)
    expect(end).not.toHaveBeenCalled()
    expect(files.ended).toEqual([])
    expect(controls.interrupts).toBe(0)
    expect(controls.launches).toEqual([])
    expect(controls.terminalViews).toEqual([])
    expect(controls.standings.carried.filter(call => call.command === 'composerSteer')).toEqual([])
    expect(trace.some(row => row.answer === 'failed')).toBe(false)
  }
  const report = (title: string) => console.log('RETAINED8660', JSON.stringify({
    title, trace, setup: initial, submits: submit.mock.calls.length, queue: queue.mock.calls.length,
    edits: edit.mock.calls.length, ends: end.mock.calls.length, discards: discard.mock.calls.length,
    settlements: settle.mock.calls, pending: persisted().map(row => row.actionId),
    notes: controls.drafts.all().map(d => d.id), files: files.kept(session).attachments.length
  }))
  return { submit, read, trace, discard, settle, capture, script, effects, report }
}

function state(outcome: Outcome) {
  const line = screen.getByTestId('send-state')
  expect(line).toHaveAttribute('data-state', outcome)
  expect(line).toHaveTextContent(outcome === 'applied' ? 'Applied' :
    outcome === 'refused' ? 'Refused by the host' : 'Outcome unknown')
}

function preserved(p: Phone, saved: ReturnType<Phone['files']['kept']>) {
  expect(field()).toHaveValue(note)
  expect(p.controls.drafts.all()).toMatchObject([{
    id: p.draft.id, text: note, sessionId: session, ...p.sentTo, attachments: p.draft.attachments
  }])
  expect(p.files.kept(session)).toEqual(saved)
  expect(p.files.textOf(session)).toBe(saved.made ? note : null)
  if (saved.made) expect(screen.getByTestId('m-upload')).toHaveTextContent(file.original_file_name)
  else expect(screen.queryByTestId('m-upload')).toBeNull()
}

it('checks a v1 file Queue when the ordinary applied receipt precedes file restoration', async () => {
  const p = phone(true)
  const { actionId } = await released(p, true, true)
  if (!actionId) throw new Error('Missing released action')
  const saved = structuredClone(p.files.kept(session))
  const log = observe(p)
  log.script.set(actionId, 'applied')
  const files = pause()
  const create = p.port.draftCreate.bind(p.port)
  const restoreFiles = vi.spyOn(p.port, 'draftCreate').mockImplementation(async (...args) => {
    await files.wait
    return create(...args)
  })
  const review = vi.spyOn(p.port, 'draftRead')
  const { person, drafts } = await p.mount(async view => {
    try {
      await waitFor(() => expect(restoreFiles).toHaveBeenCalled(), timeout)
      await waitFor(() => state('applied'), timeout)
      await waitFor(() => expect(field()).toHaveValue(note), timeout)
      await view.drafts.settled()
      expect(view.uploads.ready(session)).toBe(false)
      expect(persisted()).toEqual([])
    } finally {
      await act(async () => { files.release(); await files.wait })
    }
  })
  const token = p.controls.standings.tokenOf(session)
  expect(token).toBeTruthy()
  expect(token).not.toBe(opening)
  expect(log.trace).toEqual([
    { id: actionId, paired: true, answer: 'noPairedProof' },
    { id: actionId, paired: false, answer: 'applied', method: 'agent.prompt.queue', revision: '1' }
  ])
  const params = { session_id: session, action_id: actionId }
  expect(log.read.mock.calls).toEqual([[params, token, 'pairedDraft'], [params, token]])
  expect(screen.getByText(reviewNote)).toBeVisible()
  preserved(p, saved)
  expect(button('Send')).toBeDisabled()
  const check = await screen.findByRole('button', { name: 'Check draft files' }, timeout)
  expect(check).toBeEnabled()
  expect(retry()).toBeNull()
  expect(review).not.toHaveBeenCalled()
  await person.click(check)
  await waitFor(() => expect(button('Send')).toBeEnabled(), timeout)
  expect(review).toHaveBeenCalledTimes(1)
  expect(review.mock.calls[0]?.[2]).toEqual({
    opening: token, expected: { draftId: saved.draftId, revision: saved.revision, transferIds: [file.transfer_id] }
  })
  expect(screen.queryByRole('button', { name: 'Check draft files' })).toBeNull()
  await drafts.settled()
  preserved(p, saved)
  expect(persisted()).toEqual([])
  expect(log.discard).not.toHaveBeenCalled()
  expect(log.settle).not.toHaveBeenCalled()
  log.effects(0, 0)
  cleanup()
  await p.mount()
  preserved(p, saved)
  expect(log.read).toHaveBeenCalledTimes(2)
  expect(review).toHaveBeenCalledTimes(1)
  log.effects(0, 0)
}, 20_000)

for (const shape of ['text Submit', 'file Queue'] as const) {
  const withFile = shape === 'file Queue'
  for (const outcome of ['applied', 'refused', 'unknown'] as const) {
    const title = 'restores a v1 ' + shape + ' without shown after an ordinary ' + outcome + ' receipt'
    it(title, async () => {
      const p = phone(withFile)
      const { actionId } = await released(p, withFile, true)
      if (!actionId) throw new Error('Missing released action')
      const saved = structuredClone(p.files.kept(session))
      // This case checks the status after file restoration. The opposite order
      // above requires a deliberate check of the still-bound files.
      const receipt = withFile && outcome === 'applied' ? pause() : null
      const log = observe(p, receipt?.wait)
      log.script.set(actionId, outcome)
      const { person, drafts } = await p.mount()
      if (receipt) {
        try {
          await waitFor(() => expect(log.read).toHaveBeenCalledTimes(2), timeout)
          expect(button('Send')).toBeDisabled()
          expect(log.trace).toEqual([{ id: actionId, paired: true, answer: 'noPairedProof' }])
        } finally {
          await act(async () => { receipt.release(); await receipt.wait })
        }
      }
      const token = p.controls.standings.tokenOf(session)
      expect(token).toBeTruthy()
      expect(token).not.toBe(opening)
      const params = { session_id: session, action_id: actionId }
      const method = withFile ? 'agent.prompt.queue' : 'agent.prompt.submit'
      await waitFor(() => expect(log.trace.slice(0, 2), 'v1 status lookup').toEqual([
        { id: actionId, paired: true, answer: 'noPairedProof' },
        { id: actionId, paired: false, answer: outcome, method, revision: '1' }
      ]), timeout)
      expect(log.read.mock.calls.slice(0, 2)).toEqual([[params, token, 'pairedDraft'], [params, token]])
      await waitFor(() => state(outcome), timeout)
      expect(screen.getByTestId('sent-earlier')).toHaveTextContent('Sent under an earlier opening of this session.')
      await drafts.settled()
      preserved(p, saved)
      log.effects(0, 0)
      expect(log.discard).not.toHaveBeenCalled()
      expect(log.settle).not.toHaveBeenCalled()
      if (outcome === 'unknown') {
        expect(persisted()).toMatchObject([{ localId, actionId, storedDraftId: p.draft.id }])
        expect(screen.getByText(warning)).toHaveAttribute('role', 'status')
        expect(button('Send')).toBeDisabled()
        await waitFor(() => expect(retry()).toBeEnabled(), timeout)
        const before = log.trace.length
        await person.click(button('I checked; send anyway'))
        await waitFor(() => expect(log.submit).toHaveBeenCalledTimes(1), timeout)
        expect(log.trace.slice(before, before + 2)).toMatchObject([
          { id: actionId, paired: true, answer: 'noPairedProof' },
          { id: actionId, paired: false, answer: 'unknown', method }
        ])
        const [body, current, quote] = log.submit.mock.calls[0]
        expect(current).toBe(token)
        expect(quote).toEqual(withFile ? undefined : { action_id: actionId, revision: '1' })
        expect(body).toMatchObject({ text: withFile ? null : note, draft_id: saved.draftId })
        log.effects(1, withFile ? 1 : 0)
      } else {
        expect(persisted()).toEqual([])
        expect(retry()).toBeNull()
        expect(screen.queryByText(warning)).toBeNull()
        expect(screen.queryByRole('button', { name: 'Review earlier prompt' })).toBeNull()
        if (outcome === 'applied') expect(screen.getByText(reviewNote)).toBeVisible()
        await waitFor(() => expect(button('Send')).toBeEnabled(), timeout)
        cleanup()
        const reads = log.read.mock.calls.length
        await p.mount()
        preserved(p, saved)
        expect(persisted()).toEqual([])
        expect(log.read).toHaveBeenCalledTimes(reads)
        expect(log.discard).not.toHaveBeenCalled()
        log.effects(0, 0)
      }
      log.report(title)
    }, 20_000)
  }

  const title = 'offers a separate message for a v1 ' + shape + ' with no action ID or native proof'
  it(title, async () => {
    const p = phone(withFile)
    const { restored } = await released(p, withFile, false)
    const saved = structuredClone(p.files.kept(session))
    const log = observe(p)
    const { person } = await p.mount()
    state('unknown')
    expect(screen.getByText(warning)).toHaveAttribute('role', 'status')
    expect(button('Send')).toBeDisabled()
    expect(retry()).toBeNull()
    expect(screen.queryByRole('button', { name: 'Check again' })).toBeNull()
    preserved(p, saved)
    log.effects(0, 0)
    await person.click(await screen.findByRole('button', { name: 'Review earlier prompt' }, timeout))
    const dialog = await screen.findByRole('dialog', { name: 'Review earlier prompt' }, timeout)
    expect(dialog).toHaveTextContent('The earlier prompt may still run.')
    await person.click(within(dialog).getByRole('button', { name: 'Write a new message' }))
    const editor = await within(dialog).findByRole('textbox', { name: 'New message' }, timeout)
    expect(editor).toHaveValue('')
    const submit = within(dialog).getByRole('button', { name: 'Send new message' })
    await person.type(editor, note)
    expect(submit).toBeDisabled()
    await person.clear(editor)
    const separate = 'List the columns.'
    await person.type(editor, separate)
    expect(submit).toBeEnabled()
    log.effects(0, 0)
    await person.click(submit)
    await waitFor(() => expect(dialog).not.toBeInTheDocument(), timeout)
    await waitFor(() => state('applied'), timeout)
    expect(screen.getByTestId('earlier-actions')).toHaveTextContent('Outcome unknown')
    expect(screen.getByTestId('earlier-actions')).toHaveTextContent(note)
    expect(log.submit.mock.calls[0][0]).toMatchObject({ text: separate, draft_id: null })
    expect(log.submit.mock.calls[0][2]).toBeUndefined()
    expect(persisted()).toEqual([restored])
    cleanup()
    await p.mount()
    state('unknown')
    expect(button('Review earlier prompt')).toBeEnabled()
    expect(button('Send')).toBeDisabled()
    expect(retry()).toBeNull()
    expect(persisted()).toEqual([restored])
    expect(log.read).not.toHaveBeenCalled()
    expect(log.discard).not.toHaveBeenCalled()
    log.effects(1, 0)
    preserved(p, saved)
    log.report(title)
  }, 20_000)
}

for (const path of ['direct', 'delayed'] as const) {
  for (const outcome of ['applied', 'refused'] as const) {
    const title = 'keeps both file decisions distinct after a ' + path + ' ' + outcome + ' second Submit'
    it(title, async () => {
      const p = phone(true)
      const { controls, files } = p
      const log = observe(p)
      const { person, drafts } = await p.mount()
      await waitFor(() => expect(button('Send')).toBeEnabled(), timeout)
      const ready = performance.now() + SETTLE_MS
      await waitFor(() => expect(performance.now()).toBeGreaterThan(ready), timeout)
      controls.leaveNextSendUnconfirmed()
      await person.click(button('Send'))
      await waitFor(() => expect(retry()).toBeEnabled(), timeout)
      await drafts.settled()
      const [original] = persisted()
      const first = original.actionId
      if (!first) throw new Error('Missing first action')
      const mark = files.kept(session)
      expect(mark.submittedActionId).toBe(first)
      expect(original).toMatchObject({
        state: 'unknown', text: note, storedDraftId: p.draft.id,
        pairedDraft: { draftId: mark.draftId, revision: mark.revision, transferIds: [file.transfer_id] }
      })
      expect(log.submit.mock.calls[0][2]).toBeUndefined()
      log.effects(1, 1)
      if (path === 'delayed') controls.leaveNextSendUnconfirmed()
      else if (outcome === 'refused') files.refuseNextPrompt()
      const before = log.trace.length
      await person.click(button('I checked; send anyway'))
      await waitFor(() => expect(log.capture).toHaveBeenCalledTimes(2), timeout)
      const second = log.capture.mock.calls[1][2]
      expect(second).toBeTruthy()
      expect(second).not.toBe(first)
      expect(log.trace[before]).toMatchObject({ id: first, paired: true, answer: 'unknown', revision: '1' })
      expect(log.read.mock.invocationCallOrder[before]).toBeLessThan(log.submit.mock.invocationCallOrder[1])
      const [body, token, quote] = log.submit.mock.calls[1]
      expect(quote).toEqual({ action_id: first, revision: '1' })
      expect(token).toBe(controls.standings.tokenOf(session))
      expect(body).toMatchObject({ text: null, draft_id: mark.draftId,
        expected: { draftId: mark.draftId, transferIds: [file.transfer_id] } })
      expect(BigInt(body.expected?.revision ?? '0')).toBeGreaterThan(BigInt(mark.revision ?? '0'))
      expect(files.texts.map(row => row.text)).toEqual([note, note])
      if (path === 'delayed') {
        await waitFor(() => expect(persisted().map(row => row.actionId)).toEqual([first, second]), timeout)
        const newer = persisted()[1]
        const kept = structuredClone(files.kept(session))
        expect(kept.submittedActionId).toBe(second)
        expect(newer.localId).not.toBe(original.localId)
        expect(newer.pairedDraft?.revision).toBe(kept.revision)
        await waitFor(() => expect(log.trace, 'superseded status lookup').toContainEqual({
          id: first, paired: false, answer: 'unknown', method: 'agent.prompt.submit', revision: '1'
        }), timeout)
        expect(log.trace).toContainEqual({ id: first, paired: true, answer: 'noPairedProof' })
        expect(log.trace).toContainEqual({
          id: second, paired: true, answer: 'unknown', method: 'agent.prompt.submit', revision: '1'
        })
        expect(button('Send')).toBeDisabled()
        expect(retry()).toBeNull()
        expect(button('Review earlier prompt')).toBeEnabled()
        expect(log.settle).not.toHaveBeenCalled()
        preserved(p, kept)
        log.effects(2, 2)
        log.script.set(second, outcome)
        await person.click(button('Check again'))
        await waitFor(() => expect(log.settle.mock.calls).toEqual([[session, second, outcome === 'applied']]), timeout)
      }
      await waitFor(() => state(outcome), timeout)
      await waitFor(() => expect(persisted().map(row => row.actionId)).toEqual([first]), timeout)
      expect(screen.getByTestId('earlier-actions')).toHaveTextContent('Outcome unknown')
      expect(screen.getByTestId('earlier-actions')).toHaveTextContent(note)
      expect(files.kept(session).submittedActionId).toBeNull()
      if (outcome === 'applied') {
        await waitFor(() => expect(field()).toHaveValue(''), timeout)
        await waitFor(() => expect(screen.queryByTestId('m-upload')).toBeNull(), timeout)
        expect(files.kept(session).made).toBe(false)
        await drafts.settled()
        expect(controls.drafts.all()).toEqual([])
        await person.type(field(), 'Next total.')
        await waitFor(() => expect(controls.drafts.all().map(d => d.text)).toEqual(['Next total.']), timeout)
      } else {
        preserved(p, files.kept(session))
        expect(files.kept(session).attachments).toEqual([{ handle: file }])
        expect(log.discard).not.toHaveBeenCalled()
      }
      await drafts.settled()
      const kept = structuredClone(files.kept(session))
      const notes = structuredClone(controls.drafts.all())
      const discards = log.discard.mock.calls.length
      const checks = log.trace.length
      log.effects(2, 2)
      // The older action has no remaining mark. Its opposite result can settle
      // the row but has no claim on the note or any files left by the second.
      cleanup()
      const next = await p.mount()
      await waitFor(() => expect(log.trace.slice(checks, checks + 2), 'superseded status lookup').toMatchObject([
        { id: first, paired: true, answer: 'noPairedProof' },
        { id: first, paired: false, answer: 'unknown' }
      ]), timeout)
      state('unknown')
      expect(button('Send')).toBeDisabled()
      expect(screen.getByText(warning)).toHaveAttribute('role', 'status')
      await waitFor(() => expect(button('Check again')).toBeEnabled(), timeout)
      const older = outcome === 'applied' ? 'refused' : 'applied'
      log.script.set(first, older)
      await next.person.click(button('Check again'))
      await waitFor(() => state(older), timeout)
      expect(log.trace.at(-1)).toMatchObject({ id: first, paired: false, answer: older })
      expect(persisted()).toEqual([])
      expect(screen.queryByText(warning)).toBeNull()
      expect(screen.queryByRole('button', { name: 'Review earlier prompt' })).toBeNull()
      expect(retry()).toBeNull()
      await waitFor(() => expect(button('Send')).toBeEnabled(), timeout)
      await next.drafts.settled()
      expect(controls.drafts.all()).toEqual(notes)
      expect(field()).toHaveValue(outcome === 'applied' ? 'Next total.' : note)
      expect(files.kept(session)).toEqual(kept)
      expect(screen.queryAllByTestId('m-upload')).toHaveLength(kept.attachments.length)
      expect(log.discard).toHaveBeenCalledTimes(discards)
      expect(log.settle.mock.calls).toEqual(path === 'direct' ? [] : [[session, second, outcome === 'applied']])
      log.effects(2, 2)
      log.report(title)
    }, 25_000)
  }
}
