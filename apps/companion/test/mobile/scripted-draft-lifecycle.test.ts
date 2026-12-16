import { expect, it } from 'vitest'

import { fakeHost } from '../../src/host/fake'
import { CHANGED_BEFORE_REMOVE } from '../../src/model/transfer-words'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const subject = { sessionId: session, sessionEpoch: '1' }
const opening = 'phone-screen'
const target = {
  subject: { session_id: session, application_instance_id: 'a1a1a1a1-0000-4000-8000-000000000001' },
  binding_revision: '4'
}
const file = {
  transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000801', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
  original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: session,
  declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
  published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
}
const conflict = { code: 'DRAFT_CONFLICT', message: CHANGED_BEFORE_REMOVE }
const absent = { code: 'OUTCOME_UNKNOWN', noPairedProof: true }
const note = 'Check this report.'

async function draft() {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  await port.openSession({ ...subject, grantId: null, opening })
  const files = controls.pairedUploads
  files.keep(session, file)
  const { draftId, revision } = files.setText(session, note)
  const expected = { draftId, revision, transferIds: [file.transfer_id] }
  const press = { opening, expected }
  let presses = 0
  const submit = async (queue = false, localId = `local:${session}:${++presses}-test`) => {
    const request = { target, draft_id: draftId, text: null, expected, localId }
    const reply = queue ? await port.composerQueue(request, opening) : await port.composerSubmit(request, opening)
    if (!reply.action_id) throw new Error('Missing action on a file prompt')
    return { id: reply.action_id, reply }
  }
  const read = (id: string, purpose?: 'pairedDraft') =>
    port.actionRead({ action_id: id, session_id: session }, opening, purpose)
  const paired = (id: string) => read(id, 'pairedDraft')
  const clear = () => port.draftEnd(subject, session, press)
  const review = () => port.draftRead(subject, session, press)
  return { port, controls, files, submit, read, paired, clear, review, press }
}

it('keeps the pending file mark on an ordinary applied receipt', async () => {
  const { controls, files, submit, read, paired } = await draft()
  controls.leaveNextSendUnconfirmed()
  const { id } = await submit()
  const before = structuredClone(files.kept(session))
  expect(before.submittedActionId).toBe(id)
  controls.readReceiptsAs('applied')
  expect((await read(id)).receipt.state).toBe('applied')
  expect(files.kept(session), 'Ordinary lookup retired the file mark').toEqual(before)
  expect(files.textOf(session)).toBe(note)
  expect((await paired(id)).receipt.state).toBe('applied')
  expect(files.kept(session).made).toBe(false)
})

it('rejects a superseded paired lookup before it consumes a worker answer', async () => {
  const { controls, files, submit, paired, read } = await draft()
  const held = controls.holdSendsAsReceived()
  const first = await submit()
  const second = await submit(true)
  expect(first.id).not.toBe(second.id)
  expect(files.kept(session).submittedActionId).toBe(second.id)
  controls.readReceiptsAs('unknown', 'applied')
  await expect(paired(first.id), 'The old action used the new mark').rejects.toMatchObject(absent)
  expect((await read(first.id)).receipt.state).toBe('unknown')
  expect(files.kept(session).submittedActionId).toBe(second.id)
  expect((await paired(second.id)).receipt).toMatchObject({ state: 'applied', method: 'agent.prompt.queue' })
  held.settle()
  expect(files.kept(session).made).toBe(false)
  expect(controls.submissions).toBe(2)
})

it('keeps a recorded draft when Clear follows a refused receipt', async () => {
  const { controls, files, submit, paired, clear } = await draft()
  const original = structuredClone(files.kept(session))
  controls.leaveNextSendUnconfirmed()
  const { id } = await submit()
  controls.readReceiptsAs('refused')
  expect((await paired(id)).receipt.state).toBe('refused')
  expect(files.kept(session)).toEqual(original)
  await expect(clear(), 'Clear removed the worker record').rejects.toMatchObject(conflict)
  expect(files.kept(session)).toEqual(original)
  expect(files.textOf(session)).toBe(note)
  expect(files.ended).toEqual([])
  await expect(paired(id)).rejects.toMatchObject(absent)
  expect(controls.submissions).toBe(1)
})

it('keeps the recorded draft without a local offer while a mark waits', async () => {
  const { controls, files, submit, paired, clear, review } = await draft()
  controls.holdSendsAsReceived()
  const { id } = await submit(true)
  expect((await paired(id)).receipt.state).toBe('received')
  const before = structuredClone(files.kept(session))
  expect(before.submittedActionId).toBe(id)
  await expect(clear(), 'Clear removed the pending record').rejects.toMatchObject(conflict)
  expect(await review()).not.toHaveProperty('localRelease')
  expect(files.kept(session)).toEqual(before)
  expect(files.ended).toEqual([])
})

it('requires fresh proof after retirement and forgets it on a new draft', async () => {
  const { files, controls, submit, paired } = await draft()
  const { id } = await submit()
  expect(files.kept(session).made).toBe(false)
  expect(files.textOf(session)).toBeNull()
  expect((await paired(id)).receipt).toMatchObject({ state: 'applied', action_id: id })
  files.keep(session, file)
  const next = structuredClone(files.kept(session))
  await expect(paired(id), 'A replacement inherited retired proof').rejects.toMatchObject(absent)
  expect(files.kept(session)).toEqual(next)
  expect(controls.submissions).toBe(1)
})

it('rejects a paired read of an inline action but allows an ordinary lookup', async () => {
  const { port, files, controls, paired, read } = await draft()
  const before = structuredClone(files.kept(session))
  controls.holdSendsAsReceived()
  const answer = await port.composerSubmit({ target, draft_id: null, text: 'A different note.' }, opening)
  if (!answer.action_id) throw new Error('Missing inline action')
  await expect(paired(answer.action_id), 'An inline receipt passed as paired proof').rejects.toMatchObject(absent)
  expect((await read(answer.action_id)).receipt.state).toBe('received')
  expect(files.kept(session)).toEqual(before)
})

it('reads a detached delivery without removing a later edit', async () => {
  const { files, controls, submit, paired } = await draft()
  controls.leaveNextSendUnconfirmed()
  const { id } = await submit()
  files.setText(session, 'New text')
  const edited = structuredClone(files.kept(session))
  expect(edited.submittedActionId).toBeNull()
  controls.readReceiptsAs('applied')
  expect((await paired(id)).receipt.state).toBe('applied')
  expect(files.kept(session)).toEqual(edited)
  expect(files.textOf(session)).toBe('New text')
})

it('distinguishes a mark before transport from a host record', async () => {
  const { files, controls, press, paired, clear } = await draft()
  const staged = '8a7b6c50-22bb-4c3d-8e4f-000000000902'
  files.capturePrompt(session, press.expected.draftId, staged)
  await expect(paired(staged)).rejects.toMatchObject({ code: 'INVALID_ARGUMENT' })
  expect(files.kept(session).submittedActionId).toBe(staged)
  await clear()
  expect(files.ended).toEqual([session])
  expect(files.kept(session).made).toBe(false)
  expect(controls.submissions).toBe(0)
})

it('correlates only the active Send or Queue without changing worker parameters', async () => {
  const { controls, files, submit, paired, press } = await draft()
  const held = controls.holdSendsAsReceived()
  const first = await submit(false, `local:${session}:8a7b6c50-22bb-4c3d-8e4f-000000000314`)
  expect(files.kept(session)).toMatchObject({ submittedActionId: first.id, submittedLocalId: `local:${session}:8a7b6c50-22bb-4c3d-8e4f-000000000314` })
  const second = await submit(true, `local:${session}:a-paste`)
  expect(files.kept(session)).toMatchObject({ submittedActionId: second.id, submittedLocalId: `local:${session}:a-paste` })
  const body = { target, draft_id: press.expected.draftId, text: null }
  expect(controls.promptParams).toEqual([body])
  expect(controls.queuedParams).toEqual([body])
  await expect(paired(first.id)).rejects.toMatchObject(absent)
  expect(controls.readActions).toEqual([])
  held.settle()
  expect((await paired(second.id)).receipt.state).toBe('applied')
  expect(files.kept(session)).toMatchObject({
    made: false, attachments: [], submittedActionId: null, submittedLocalId: null
  })
  expect(files.delivery(session)).toEqual({
    retired: true, draftId: press.expected.draftId, actionId: second.id, method: 'agent.prompt.queue'
  })
  expect((await paired(second.id)).receipt.state).toBe('applied')
  expect(controls.readActions).toEqual([second.id, second.id])
})

it('keeps the host record after reviewed local removal of a refused Send', async () => {
  const { controls, files, submit, clear, review, press, port } = await draft()
  const original = structuredClone(files.kept(session))
  files.refuseNextPrompt()
  const { reply } = await submit(false, `local:${session}:1-denied`)
  expect(reply).toMatchObject({ value: null, receipt: { state: 'refused', method: 'agent.prompt.submit' } })
  expect(files.recorded(press.expected.draftId)).toBe(true)
  expect(files.kept(session)).toEqual(original)
  expect(await review()).not.toHaveProperty('localRelease')
  await expect(clear()).rejects.toMatchObject(conflict)
  expect(files.kept(session)).toEqual(original)
  expect(files.textOf(session)).toBe(note)
  const checked = await review()
  if (!checked || !('localRelease' in checked) || typeof checked.localRelease !== 'string') {
    throw new Error('Missing local offer after recorded refusal')
  }
  const choice = { ...press, localRelease: checked.localRelease }
  await port.draftEnd(subject, session, choice)
  expect(files.kept(session).made).toBe(false)
  expect(files.recorded(press.expected.draftId)).toBe(true)
  expect(files.ended).toEqual([])
  expect(controls.submissions).toBe(1)
  expect(controls.promptParams).toHaveLength(1)
})

it('does not offer local removal for a generic conflict or an unknown discard', async () => {
  const { files, clear, review, press } = await draft()
  files.refuseNextEnd(conflict)
  await expect(clear()).rejects.toMatchObject(conflict)
  expect(await review()).not.toHaveProperty('localRelease')
  files.refuseNextEnd({ code: 'OUTCOME_UNKNOWN', message: 'No answer' })
  await expect(clear()).rejects.toMatchObject({ code: 'OUTCOME_UNKNOWN' })
  expect(await review()).not.toHaveProperty('localRelease')
  expect(files.recorded(press.expected.draftId)).toBe(false)
  expect(files.textOf(session)).toBe(note)
  expect(files.ended).toEqual([])
})

it('refuses a release after another opening or a changed list', async () => {
  const { files, submit, port, press, review, clear } = await draft()
  files.refuseNextPrompt()
  const { reply } = await submit(true)
  expect(reply.receipt?.state).toBe('refused')
  await expect(clear()).rejects.toMatchObject(conflict)
  const first = await review()
  if (!first || !('localRelease' in first) || typeof first.localRelease !== 'string') throw new Error('No first review')
  const other = { ...press, opening: 'new-opening', localRelease: first.localRelease }
  await port.openSession({ sessionId: session, grantId: null, opening: other.opening })
  await expect(port.draftEnd(subject, session, other)).rejects.toMatchObject(conflict)
  const next = { ...press, opening: other.opening }
  await expect(port.draftEnd(subject, session, next)).rejects.toMatchObject(conflict)
  const later = await port.draftRead(subject, session, next)
  if (!later || !('localRelease' in later) || typeof later.localRelease !== 'string') throw new Error('No later review')
  expect(later.localRelease).not.toBe(first.localRelease)
  const extra = { ...file, transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000802' }
  files.keep(session, extra)
  const changed = { ...next, localRelease: later.localRelease, expected: {
    ...next.expected, transferIds: [file.transfer_id, extra.transfer_id]
  } }
  await expect(port.draftEnd(subject, session, changed)).rejects.toMatchObject(conflict)
  expect(files.kept(session).attachments).toEqual([{ handle: file }, { handle: extra }])
  expect(files.recorded(press.expected.draftId)).toBe(true)
  expect(files.ended).toEqual([])
})

it('withdraws a release when a later prompt has the same files', async () => {
  const { controls, files, submit, port, press, review, clear } = await draft()
  files.refuseNextPrompt()
  await submit()
  await expect(clear()).rejects.toMatchObject(conflict)
  const checked = await review()
  if (!checked || !('localRelease' in checked) || typeof checked.localRelease !== 'string') throw new Error('Missing review')
  const choice = { ...press, localRelease: checked.localRelease }
  controls.leaveNextSendUnconfirmed()
  const { id } = await submit(true, `local:${session}:2-other`)
  await expect(port.draftEnd(subject, session, choice)).rejects.toMatchObject(conflict)
  expect(files.kept(session)).toMatchObject({ submittedActionId: id, submittedLocalId: `local:${session}:2-other` })
  expect(await review()).not.toHaveProperty('localRelease')
  expect(files.textOf(session)).toBe(note)
  expect(files.ended).toEqual([])
})

it('does not report absent proof on a missing session, wrong scope or failed link', async () => {
  const { port, controls, files, submit, paired } = await draft()
  controls.leaveNextSendUnconfirmed()
  const { id } = await submit()
  const before = structuredClone(files.kept(session))
  const strict = { code: 'OUTCOME_UNKNOWN', message: 'The receipt does not match the request.' }
  const lookup = async (session_id: string | null) => {
    const call = port.actionRead({ action_id: id, session_id }, undefined, 'pairedDraft')
    await expect(call).rejects.toMatchObject(strict)
    await expect(call).rejects.not.toHaveProperty('noPairedProof')
  }
  await lookup(null)
  await lookup('8a7b6c50-22bb-4c3d-8e4f-000000000102')
  controls.standings.say(session, { state: 'reconnecting', reason: 'Awaiting contact', capacity: false })
  const lost = paired(id)
  await expect(lost).rejects.toMatchObject({ code: 'RESOURCE_UNAVAILABLE' })
  await expect(lost).rejects.not.toHaveProperty('noPairedProof')
  expect(controls.readActions).toEqual([])
  expect(files.kept(session)).toEqual(before)
})

it('does not treat manual absence as proof of a delivered action', async () => {
  const { files, controls, submit, paired, read } = await draft()
  controls.leaveNextSendUnconfirmed()
  const { id } = await submit()
  files.sent(session)
  controls.readReceiptsAs('applied')
  await expect(paired(id)).rejects.toMatchObject(absent)
  expect(controls.readActions).toEqual([])
  expect((await read(id)).receipt.state).toBe('applied')
  await expect(paired(id)).rejects.toMatchObject(absent)
  expect(files.delivery(session)).toBeUndefined()
})

it('drops the retired proof on Forget', async () => {
  const { port, files, submit, paired } = await draft()
  const { id } = await submit()
  expect((await paired(id)).receipt.state).toBe('applied')
  await port.hostsForget('studio-reference')
  expect(files.delivery(session)).toBeUndefined()
  expect(files.kept(session).made).toBe(false)
})

it('requires a fresh applied receipt and a live opening for a retired action', async () => {
  const { port, controls, files, submit, paired } = await draft()
  const { id } = await submit()
  const proof = structuredClone(files.delivery(session))
  const ambient = port.actionRead({ action_id: id, session_id: session }, undefined, 'pairedDraft')
  await expect(ambient).rejects.toMatchObject({ code: 'OUTCOME_UNKNOWN' })
  await expect(ambient).rejects.not.toHaveProperty('noPairedProof')
  for (const state of ['refused', 'rejected', 'unknown', 'received'] as const) {
    controls.readReceiptsAs(state)
    const stale = paired(id)
    await expect(stale).rejects.toMatchObject({ code: 'OUTCOME_UNKNOWN' })
    await expect(stale).rejects.not.toHaveProperty('noPairedProof')
    expect(files.delivery(session)).toEqual(proof)
    expect(files.kept(session).submittedLocalId).toBeNull()
  }
  controls.readReceiptsAs('applied')
  expect((await paired(id)).receipt.state).toBe('applied')
  expect(controls.readActions).toEqual([id, id, id, id, id])
  expect(controls.submissions).toBe(1)
})

it('does not permit a status fallback on an ambient read without a proof', async () => {
  const { port, controls, paired } = await draft()
  const id = '8a7b6c50-22bb-4c3d-8e4f-000000000920'
  const ambient = port.actionRead({ action_id: id, session_id: session }, undefined, 'pairedDraft')
  await expect(ambient).rejects.toMatchObject({ code: 'OUTCOME_UNKNOWN' })
  await expect(ambient).rejects.not.toHaveProperty('noPairedProof')
  await expect(paired(id)).rejects.toMatchObject(absent)
  expect(controls.readActions).toEqual([])
})

it('rejects a different session or malformed local ID before dispatch', async () => {
  const { submit, files, controls } = await draft()
  const before = structuredClone(files.kept(session))
  await expect(submit(true, 'local:another:1-abc')).rejects.toMatchObject(conflict)
  await expect(submit(false, `local:${session}:invalid`)).rejects.toMatchObject(conflict)
  expect(files.kept(session)).toEqual(before)
  expect(controls.submissions).toBe(0)
  expect(controls.queuedParams).toEqual([])
  expect(controls.promptParams).toEqual([])
})

it('consumes the review on a mismatched release without deleting the record', async () => {
  const { files, submit, clear, review, port, press } = await draft()
  files.refuseNextPrompt()
  await submit()
  await expect(clear()).rejects.toMatchObject(conflict)
  const checked = await review()
  if (!checked || !('localRelease' in checked) || typeof checked.localRelease !== 'string') throw new Error('No offer')
  const before = structuredClone(files.kept(session))
  const wrong = { ...press, localRelease: '8a7b6c50-22bb-4c3d-8e4f-000000000920' }
  await expect(port.draftEnd(subject, session, wrong)).rejects.toMatchObject(conflict)
  const repeat = { ...press, localRelease: checked.localRelease }
  await expect(port.draftEnd(subject, session, repeat)).rejects.toMatchObject(conflict)
  expect(await review()).not.toHaveProperty('localRelease')
  expect(files.kept(session)).toEqual(before)
  expect(files.textOf(session)).toBe(note)
  expect(files.recorded(press.expected.draftId)).toBe(true)
  expect(files.ended).toEqual([])
})

it('allows Clear after interruption before the host records the file prompt', async () => {
  const { files, submit, clear, paired, press, controls } = await draft()
  files.interruptNextPrompt()
  const { id, reply } = await submit()
  expect(reply).toMatchObject({ action_id: id, receipt: null, value: null })
  expect(files.recorded(press.expected.draftId)).toBe(false)
  expect(files.kept(session).submittedActionId).toBe(id)
  await expect(paired(id)).rejects.toMatchObject({ code: 'INVALID_ARGUMENT' })
  expect(files.textOf(session)).toBe(note)
  await clear()
  expect(files.ended).toEqual([session])
  expect(controls.submissions).toBe(1)
  expect(files.kept(session).made).toBe(false)
})

it('keeps the release bound to the reviewed metadata as well as the IDs', async () => {
  const { files, submit, clear, review, port, press } = await draft()
  files.refuseNextPrompt()
  await submit()
  await expect(clear()).rejects.toMatchObject(conflict)
  const checked = await review()
  if (!checked || !('localRelease' in checked) || typeof checked.localRelease !== 'string') throw new Error('No offer')
  const choice = { ...press, localRelease: checked.localRelease }
  files.kept(session).attachments[0] = { handle: { ...file, original_file_name: 'different.pdf' } }
  await expect(port.draftEnd(subject, session, choice)).rejects.toMatchObject(conflict)
  expect(files.kept(session).made).toBe(true)
  expect(files.ended).toEqual([])
  expect(files.recorded(press.expected.draftId)).toBe(true)
})
