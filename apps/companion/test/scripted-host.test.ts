/**
 * The scripted host answers and refuses the published methods as a real host does.
 *
 * A page that passes against it sends what a real host takes, so its refusals are the codes the
 * session's worker and the daemon answer with, in the order they check: a parameter map the method
 * does not take, an instance the session does not have, a suspended binding, a binding revision
 * that moved on, a turn that is not the one running, and a capability that is not usable now.
 */

import { describe, expect, it } from 'vitest'

import type {
  AgentMutationTarget,
  AgentSubject,
  GrantCreateParams,
  RoleSelection
} from '@kalareach/protocol'
import { base64UrlToBytes } from '@kalareach/protocol'

import { fakeHost } from '../src/host/fake'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SESSION_BUILD = '8a7b6c50-22bb-4c3d-8e4f-000000000102'
const INSTANCE_MAIN = 'a1a1a1a1-0000-4000-8000-000000000001'
const INSTANCE_BUILD = 'a1a1a1a1-0000-4000-8000-000000000002'
const APPROVAL = 'b2b2b2b2-0000-4000-8000-000000000001'
const PHONE = 'd4d4d4d4-0000-4000-8000-000000000001'
const RETIRED_PHONE = 'd4d4d4d4-0000-4000-8000-000000000002'
const SHORT_TABLET = 'd4d4d4d4-0000-4000-8000-000000000005'
const ENVIRONMENT = '3f1a2c40-11aa-4b2c-9d3e-000000000001'

const main: AgentSubject = { session_id: SESSION_MAIN, application_instance_id: INSTANCE_MAIN }
const build: AgentSubject = { session_id: SESSION_BUILD, application_instance_id: INSTANCE_BUILD }

function target(subject: AgentSubject, revision = '4'): AgentMutationTarget {
  return { subject, binding_revision: revision }
}

describe("the scripted host and the agent's methods", () => {
  it('refuses a parameter map the method does not take, before anything else', async () => {
    const { port } = fakeHost()
    await expect(
      port.agentSnapshot({ subject: main, from_node: null, limit: 10 } as never)
    ).rejects.toMatchObject({ code: 'INVALID_ARGUMENT' })
    await expect(
      port.composerSubmit({ target: target(main), draft_id: null, text: '' })
    ).rejects.toMatchObject({ code: 'INVALID_ARGUMENT' })
    await expect(
      port.composerSubmit({ target: target(main), draft_id: null, text: null })
    ).rejects.toMatchObject({ code: 'INVALID_ARGUMENT' })
  })

  it('refuses an instance the session does not have as a stale subject', async () => {
    const { port } = fakeHost()
    await expect(
      port.agentCapabilities({ subject: { ...main, application_instance_id: INSTANCE_BUILD } })
    ).rejects.toMatchObject({ code: 'STALE_SESSION' })
  })

  it('refuses a mutation prepared against a binding that has moved on', async () => {
    const { port, controls } = fakeHost()
    controls.records.moveBinding(SESSION_MAIN)
    await expect(
      port.composerSubmit({ target: target(main, '4'), draft_id: null, text: 'hello' })
    ).rejects.toMatchObject({ code: 'STALE_SESSION' })
    const moved = await port.composerSubmit({ target: target(main, '5'), draft_id: null, text: 'hello' })
    expect(moved.value?.binding_revision).toBe('5')
  })

  it('refuses every mutation while the binding is unverified, and says why', async () => {
    const { port, controls } = fakeHost()
    controls.records.suspend(SESSION_MAIN, 'The conversation changed outside this host.')
    await expect(
      port.composerSubmit({ target: target(main), draft_id: null, text: 'hello' })
    ).rejects.toMatchObject({
      code: 'DRAFT_CONFLICT',
      message: 'The conversation changed outside this host.'
    })
    const facts = await port.agentCapabilities({ subject: main })
    expect(facts.binding.rich_mutations_suspended).toBe(true)
  })

  it('checks suspension before the binding revision, and the turn before the capability', async () => {
    const { port, controls } = fakeHost()
    // Both a moved binding and a suspension: the suspension is what the worker answers.
    controls.records.moveBinding(SESSION_BUILD)
    controls.records.suspend(SESSION_BUILD, 'The conversation changed outside this host.')
    await expect(
      port.composerSubmit({ target: target(build, '4'), draft_id: null, text: 'hello' })
    ).rejects.toMatchObject({ code: 'DRAFT_CONFLICT' })
    // Both a turn that is not running and a capability the upstream lacks: the turn comes first.
    await expect(
      port.composerSteer({ target: target(main), turn_id: 'turn-1', text: 'stop' })
    ).rejects.toMatchObject({ code: 'DRAFT_CONFLICT' })
    controls.records.setCapability(SESSION_MAIN, 'agent.steer', 'incompatible')
    await expect(
      port.composerSteer({ target: target(main), turn_id: 'turn-1', text: 'stop' })
    ).rejects.toMatchObject({ code: 'DRAFT_CONFLICT' })
    await expect(
      port.composerSteer({ target: target(main), turn_id: 'turn-9', text: 'stop' })
    ).rejects.toMatchObject({ code: 'UNSUPPORTED_CAPABILITY' })
  })

  it('reads a draft attachment the way native code does, contribution and all', async () => {
    const { port } = fakeHost()
    await expect(
      port.draftAddAttachment(
        {
          draft_id: 'draft-8a7b6c50-22bb-4c3d-8e4f-000000000101',
          transfer_id: '99999999-9999-4999-8999-999999999999',
          insertion_method: 'typed_submission'
        },
        { sessionId: SESSION_MAIN }
      )
    ).rejects.toMatchObject({ code: 'INVALID_ARGUMENT' })
  })

  it('refuses what the upstream does not offer, and a turn that is not the one running', async () => {
    const { port } = fakeHost()
    await expect(
      port.composerQueue({ target: target(build), draft_id: null, text: 'later' })
    ).rejects.toMatchObject({ code: 'UNSUPPORTED_CAPABILITY' })
    await expect(
      port.composerSteer({ target: target(main), turn_id: 'turn-1', text: 'stop' })
    ).rejects.toMatchObject({ code: 'DRAFT_CONFLICT' })
  })

  it('starts a turn on a prompt, ends it on a cancellation, and records what it did', async () => {
    const { port, controls } = fakeHost()
    await port.composerSubmit({ target: target(build), draft_id: null, text: 'Build it' })
    const running = controls.records.agentOf(SESSION_BUILD).binding.turn_id
    expect(running).not.toBeNull()
    await port.composerInterrupt({ target: target(build), turn_id: running ?? '' })
    const after = controls.records.agentOf(SESSION_BUILD)
    expect(after.binding.turn_id).toBeNull()
    // The host's record holds the agent's words alone: what a person sent is shown from the phone's own record of the send.
    expect(after.entries.map((entry) => entry.text)).not.toContain('Build it')
  })

  it('answers an approval once, and only with a decision the request offered', async () => {
    const { port } = fakeHost()
    const inspected = await port.approvalInspect({ subject: main, resource_id: APPROVAL })
    expect(inspected.decoding.projection.decisions.map((each) => each.option_id)).toEqual([
      'approved',
      'approved_for_session',
      'denied'
    ])
    // What the agent sent is kept as it arrived, beside what the decoder read.
    expect(new TextDecoder().decode(base64UrlToBytes(inspected.decoding.source_bytes))).toContain(
      '"method":"execCommandApproval"'
    )

    await expect(
      port.approvalRespond({ target: target(main), resource_id: APPROVAL, option_id: 'maybe' })
    ).rejects.toMatchObject({ code: 'DRAFT_CONFLICT' })
    await expect(
      port.approvalRespond({
        target: target(main),
        resource_id: 'b2b2b2b2-0000-4000-8000-000000000009',
        option_id: 'approved'
      })
    ).rejects.toMatchObject({ code: 'STALE_SESSION' })
    // An answer is a mutation like any other: prepared at a binding that moved, or where the
    // approval capability is not usable now, it is refused.
    await expect(
      port.approvalRespond({ target: target(main, '3'), resource_id: APPROVAL, option_id: 'approved' })
    ).rejects.toMatchObject({ code: 'STALE_SESSION' })
    const answered = await port.approvalRespond({
      target: target(main),
      resource_id: APPROVAL,
      option_id: 'approved'
    })
    expect(answered.value?.state).toBe('resolved')
    await expect(
      port.approvalRespond({ target: target(main), resource_id: APPROVAL, option_id: 'denied' })
    ).rejects.toMatchObject({ code: 'QUESTION_RESOLVED' })
  })

  it('refuses an answer where the approval capability is not usable now', async () => {
    const { port, controls } = fakeHost()
    controls.records.setCapability(SESSION_MAIN, 'agent.approval', 'temporarily_unavailable')
    await expect(
      port.approvalRespond({ target: target(main), resource_id: APPROVAL, option_id: 'approved' })
    ).rejects.toMatchObject({ code: 'UNSUPPORTED_CAPABILITY' })
  })

  it('continues a long history in parts, and tells no count of what the bound withheld', async () => {
    const { port, controls } = fakeHost()
    for (let index = 0; index < 50; index += 1) {
      controls.records.appendEntry(SESSION_MAIN, 'message', `entry ${index}`)
    }
    controls.records.withhold(SESSION_MAIN, 2)
    const first = await port.agentSnapshot({ subject: main, from_node: null })
    expect(first.entries).toHaveLength(40)
    expect(first.withheld_entries).toBe('0')
    const from = first.continuation?.from_node ?? null
    expect(from).toBe('43')
    const rest = await port.agentSnapshot({ subject: main, from_node: from })
    expect(rest.entries).toHaveLength(13)
    expect(rest.continuation).toBeNull()
    expect(rest.withheld_entries).toBe('0')
  })

  it('counts only what each part withheld when the worker is of an earlier release', async () => {
    const { port, controls } = fakeHost()
    for (let index = 0; index < 50; index += 1) {
      controls.records.appendEntry(SESSION_MAIN, 'message', `entry ${index}`)
    }
    controls.records.answerAsAnEarlierWorker(SESSION_MAIN)
    controls.records.withhold(SESSION_MAIN, 2)
    const first = await port.agentSnapshot({ subject: main, from_node: null })
    expect(first.entries).toHaveLength(40)
    expect(first.withheld_entries).toBe('2')
    const from = first.continuation?.from_node ?? null
    expect(from).toBe('43')
    const rest = await port.agentSnapshot({ subject: main, from_node: from })
    expect(rest.entries).toHaveLength(13)
    expect(rest.continuation).toBeNull()
    expect(rest.withheld_entries).toBe('0')
  })

  it('pages retained output by cursor and byte bound, and says what it let go', async () => {
    const { port } = fakeHost()
    const early = await port.historyPage({ session_id: SESSION_MAIN, from_cursor: '0', max_bytes: '64' })
    expect(early.gap).toEqual({ from_cursor: '0', to_cursor: '2048', cause: 'retention' })
    expect(early.from_cursor).toBe('2048')
    expect(early.next_cursor).toBe('2112')
    expect(base64UrlToBytes(early.bytes)).toHaveLength(64)

    const next = await port.historyPage({
      session_id: SESSION_MAIN,
      from_cursor: early.next_cursor,
      max_bytes: '64'
    })
    expect(next.gap).toBeNull()
    expect(next.from_cursor).toBe('2112')
  })
})

describe('the scripted host and attention, review and sharing', () => {
  it('marks an item seen only at the revision the person saw', async () => {
    const { port, controls } = fakeHost()
    const failure = controls.records.attentionItem('attention.command_failed')
    const stale = await port.attentionAcknowledge({
      items: [{ key: failure.key, revision: String(Number(failure.revision) - 1) }]
    })
    expect(stale.value?.stale).toEqual([failure.key])
    const seen = await port.attentionAcknowledge({
      items: [{ key: failure.key, revision: failure.revision }]
    })
    expect(seen.value?.acknowledged).toEqual([failure.key])
    const inbox = (
      await port.attentionRead({
        session_id: null,
        include_acknowledged: false,
        max_items: '200',
        after: null
      })
    ).value
    expect(inbox.items.map((item) => item.key)).not.toContain(failure.key)
  })

  it('marks a change set reviewed up to a version it holds, and keeps newer work outstanding', async () => {
    const { port } = fakeHost()
    const change = {
      session_id: SESSION_MAIN,
      subject: {
        change_set: { session_id: SESSION_MAIN, change_set_id: 'c3c3c3c3-0000-4000-8000-000000000001' }
      }
    }
    await expect(port.reviewAcknowledge({ ...change, version: '3' })).rejects.toMatchObject({
      code: 'DRAFT_CONFLICT'
    })
    await expect(
      port.reviewAcknowledge({ ...change, session_id: SESSION_BUILD, version: '2' })
    ).rejects.toMatchObject({ code: 'INVALID_ARGUMENT' })
    const older = await port.reviewAcknowledge({ ...change, version: '1' })
    expect(older.value?.review).toMatchObject({ acknowledged_version: '1', outstanding: true })
    const current = await port.reviewAcknowledge({ ...change, version: '2' })
    expect(current.value?.review).toMatchObject({ acknowledged_version: '2', outstanding: false })
    // An older version read again is not a retreat.
    const again = await port.reviewAcknowledge({ ...change, version: '1' })
    expect(again.value?.review).toMatchObject({ acknowledged_version: '2', outstanding: false })
  })

  it('keeps a closing session in the active list until the close completes', async () => {
    const { port, controls } = fakeHost()
    const active = async () => (await port.sessionList({ environment_id: null, include_closed: false })).sessions
    const id = controls.addShellSession()
    controls.setForeground(id, 'Claude Code')
    const initial = await active()
    const request = { session_id: id }
    const subject = { sessionId: id, sessionEpoch: '1' }
    controls.withCloseAnswer('closing')
    await port.sessionClose(request, subject)
    const closing = await active()
    expect(closing.find(row => row.session_id === id)).toMatchObject({ state: 'closing', closure: null })

    controls.withCloseAnswer('held')
    const pending = port.sessionClose(request, subject)
    expect(await active()).toEqual(closing)
    controls.answerHeldCloses()
    const closed = await pending
    const others = initial.filter(row => row.session_id !== id)
    expect(await active()).toEqual(others)
    expect((await port.sessionNumbers()).value.sessions).toEqual(others)
    const all = await port.sessionList({ environment_id: null, include_closed: true })
    const { session } = await port.sessionRead(request)
    expect(all.sessions).toEqual([...others, session])
    expect(session).toMatchObject({
      session_id: id, display_number: '4', state: 'closed', closure: closed.value?.closure,
      root_process: null, application_state: null, attachment_count: '0'
    })
    expect(session.application).toBeUndefined()
    expect(controls.addShellSession()).not.toBe(id)
  })

  it('keeps a held close on the original computer when both list the same session ID', async () => {
    const { port, controls } = fakeHost()
    const choose = (reference: string) => controls.setHostInUse({ kind: 'paired', reference, name: 'Studio' })
    const active = async () => (await port.sessionList({ environment_id: null, include_closed: false })).sessions
    controls.reachAsPairedDevice()
    choose('first')
    const initial = await active()
    const opening = 'visit'
    await port.openSession({ sessionId: SESSION_MAIN, grantId: null, opening })
    controls.withCloseAnswer('held')
    const pending = port.sessionClose({ session_id: SESSION_MAIN }, { sessionId: SESSION_MAIN, sessionEpoch: '1' }, opening)
    await active()
    choose('second')
    controls.answerHeldCloses()
    await pending
    expect(await active()).toEqual(initial)
    choose('first')
    expect(await active()).toEqual(initial.filter(row => row.session_id !== SESSION_MAIN))
  })

  it('answers the inbox and the numbers under the one key the owner reads under, in the shape native code answers', async () => {
    const { port, controls } = fakeHost()
    const params = { session_id: null, include_acknowledged: false, max_items: '200', after: null }
    const inbox = await port.attentionRead(params)
    const numbers = await port.sessionNumbers()
    expect(Object.keys(inbox.key).sort()).toEqual(['epoch', 'host', 'link'])
    expect(inbox.key.host).toEqual({ kind: 'local' })
    expect(numbers.key).toEqual(inbox.key)
    expect(numbers.value.sessions.length).toBeGreaterThan(0)
    // Held at the answer, the inbox still names the key it began under, and the numbers that were
    // answered first name the same one.
    const held = controls.hold('attentionRead')
    const slow = port.attentionRead(params)
    const quick = await port.sessionNumbers()
    held.release()
    expect((await slow).key).toEqual(quick.key)
  })

  it('answers a paired host’s inbox and numbers under that host and its epoch, as the connection says them', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPairedDevice()
    const params = { session_id: null, include_acknowledged: false, max_items: '200', after: null }
    const state = await port.connectionState()
    expect(state.host).toEqual({ kind: 'paired', reference: 'studio-reference', name: 'Studio' })
    expect(state.inbox_epoch).toBeGreaterThan(0)
    const inbox = await port.attentionRead(params)
    const numbers = await port.sessionNumbers()
    expect(inbox.key).toEqual({
      host: { kind: 'paired', reference: 'studio-reference' },
      epoch: state.inbox_epoch,
      link: state.link
    })
    expect(numbers.key).toEqual(inbox.key)
  })

  it('pages the inbox and review state, and refuses a page after something it does not hold', async () => {
    const { port } = fakeHost()
    const first = (
      await port.attentionRead({
        session_id: null,
        include_acknowledged: false,
        max_items: '2',
        after: null
      })
    ).value
    expect(first.items).toHaveLength(2)
    expect(first.more).toBe(true)
    const second = (
      await port.attentionRead({
        session_id: null,
        include_acknowledged: false,
        max_items: '2',
        after: first.items[1]?.key ?? null
      })
    ).value
    expect(second.items.map((item) => item.key)).not.toContain(first.items[0]?.key)
    await expect(
      port.attentionRead({
        session_id: null,
        include_acknowledged: false,
        max_items: '2',
        after: 'attention.pending_approval|~ffffffffffffffffffffffffffffffff'
      })
    ).rejects.toMatchObject({ code: 'DRAFT_CONFLICT' })

    const reviews = await port.reviewRead({
      session_id: null,
      subject: null,
      max_reviews: '1',
      after: null
    })
    expect(reviews.reviews).toHaveLength(1)
    expect(reviews.more).toBe(true)
    const rest = await port.reviewRead({
      session_id: null,
      subject: null,
      max_reviews: '1',
      after: reviews.reviews[0]?.subject ?? null
    })
    expect(rest.reviews).toHaveLength(1)
    expect(rest.more).toBe(false)
  })

  it('refuses a whole acknowledgement that names a revision an item has not reached', async () => {
    const { port, controls } = fakeHost()
    const failure = controls.records.attentionItem('attention.command_failed')
    await expect(
      port.attentionAcknowledge({
        items: [{ key: failure.key, revision: String(Number(failure.revision) + 1) }]
      })
    ).rejects.toMatchObject({ code: 'DRAFT_CONFLICT' })
  })

  describe('an invitation', () => {
    function invitation(over: Partial<GrantCreateParams> = {}): GrantCreateParams {
      return {
        session_id: SESSION_MAIN,
        recipient_device_id: PHONE,
        parent_grant_id: null,
        selection: {
          role: 'viewer',
          history_from_cursor_ms: null,
          include_live_screen: false,
          include_question_respond: true,
          named_questions: [],
          named_approvals: []
        },
        lifetime_ms: null,
        accepted_notices: ['agent_permissions'],
        owner_confirmation: null,
        ...over
      }
    }

    it('carries the consequences its selection compiles to, in the host’s own words', async () => {
      const { port } = fakeHost()
      const carried = await port.grantNotices(invitation().selection)
      expect(carried.actions).toEqual(['session.view', 'question.respond'])
      expect(carried.notices.map((each) => each.notice)).toEqual(['agent_permissions'])
      expect(carried.notices[0]?.sentence.length).toBeGreaterThan(0)
    })

    it('is refused when the consequences accepted are not the ones it carries', async () => {
      const { port } = fakeHost()
      await expect(port.grantCreate(invitation({ accepted_notices: [] }), {})).rejects.toMatchObject({
        code: 'PERMISSION_DENIED'
      })
    })

    it('is refused for a device the host does not hold, or one it retired', async () => {
      const { port } = fakeHost()
      await expect(
        port.grantCreate(invitation({ recipient_device_id: RETIRED_PHONE }), {})
      ).rejects.toMatchObject({ code: 'PERMISSION_DENIED' })
    })

    it('is refused when it would outlast the pairing of the device it is for', async () => {
      const { port } = fakeHost()
      await expect(
        port.grantCreate(
          invitation({
            recipient_device_id: SHORT_TABLET,
            lifetime_ms: String(2 * 3_600_000),
            accepted_notices: [],
            selection: { ...invitation().selection, include_question_respond: false }
          }),
          {}
        )
      ).rejects.toMatchObject({ code: 'INVALID_ARGUMENT' })
    })

    /** A selection with `span` as its earlier-history span, or without the member when there is none. */
    function selectionWithSpan(span?: unknown): Record<string, unknown> {
      const selection: Record<string, unknown> = {
        role: 'viewer',
        history_from_cursor_ms: null,
        include_live_screen: false,
        include_question_respond: true,
        named_questions: [],
        named_approvals: []
      }
      if (span !== undefined) selection.history_back_ms = span
      return selection
    }

    function invitationWith(selection: Record<string, unknown>): GrantCreateParams {
      return { ...invitation(), selection } as unknown as GrantCreateParams
    }

    it('takes a selection without the earlier-history span', async () => {
      const { port, controls } = fakeHost()
      const selection = selectionWithSpan()
      expect('history_back_ms' in selection).toBe(false)
      await expect(port.grantNotices(selection as unknown as RoleSelection)).resolves.toBeDefined()
      await expect(port.grantCreate(invitationWith(selection), {})).resolves.toMatchObject({
        attempt: { outcome: 'happened' }
      })
      expect(controls.sharing.grants()).toHaveLength(1)
    })

    it('refuses a selection that carries the earlier-history span as null', async () => {
      const { port, controls } = fakeHost()
      const selection = selectionWithSpan(null)
      await expect(port.grantNotices(selection as unknown as RoleSelection)).rejects.toMatchObject({
        code: 'INVALID_ARGUMENT'
      })
      await expect(port.grantCreate(invitationWith(selection), {})).rejects.toMatchObject({
        code: 'INVALID_ARGUMENT'
      })
      expect(controls.sharing.grants()).toHaveLength(0)
    })

    it('refuses an earlier-history span in the words of the host, before it writes a grant', async () => {
      const { port, controls } = fakeHost()
      for (const span of [0, 3_600_000]) {
        await expect(
          port.grantCreate(invitationWith(selectionWithSpan(span)), {})
        ).rejects.toMatchObject({
          code: 'INVALID_ARGUMENT',
          message: 'this host does not take an earlier-history span with an invitation'
        })
      }
      expect(controls.sharing.grants()).toHaveLength(0)
      await expect(port.grantCreate(invitationWith(selectionWithSpan()), {})).resolves.toMatchObject({
        attempt: { outcome: 'happened' }
      })
      expect(controls.sharing.grants()).toHaveLength(1)
    })

    it('is answered with the host’s result at once, and leaves no record of the attempt', async () => {
      const { port } = fakeHost()
      const issued = await port.grantCreate(invitation(), {})
      expect(issued.attempt.phase).toBe('closed')
      expect(issued.attempt.outcome).toBe('happened')
      expect((await port.attemptsList()).attempts).toEqual([])
    })

    it('is kept as an attempt when the host’s answer is lost, and answered from the host’s record when asked', async () => {
      const { port, controls } = fakeHost()
      controls.sharing.loseNextAnswer()
      const lost = await port.grantCreate(invitation(), {})
      expect(lost.value).toBeNull()
      expect(lost.attempt.phase).toBe('unfinished')
      expect(controls.sharing.grants()).toHaveLength(1)

      // A second invitation of the same session to the same device waits for the first.
      await expect(port.grantCreate(invitation(), {})).rejects.toMatchObject({
        code: 'PERMISSION_DENIED'
      })
      const asked = await port.attemptAsk(lost.attempt.action_id)
      expect(asked.value).not.toBeNull()
      expect((await port.attemptsList()).attempts).toEqual([])
      expect(controls.sharing.grants()).toHaveLength(1)
    })

    it('is not reported as done when the host never saw it, and is closed as not done only past the bound', async () => {
      const { port, controls } = fakeHost()
      controls.sharing.loseNextRequest()
      const lost = await port.grantCreate(invitation(), {})
      expect(controls.sharing.grants()).toHaveLength(0)
      const asked = await port.attemptAsk(lost.attempt.action_id)
      expect(asked.attempt.phase).toBe('checking')
      controls.sharing.passTheBound()
      const kept = (await port.attemptsList()).attempts
      expect(kept.map((each) => [each.phase, each.outcome])).toEqual([['closed', 'not_done']])
      await port.attemptRemove(lost.attempt.action_id)
      expect((await port.attemptsList()).attempts).toEqual([])
    })

    it('is used once and expires an hour after it is issued unless the issuer chose otherwise', async () => {
      const { port } = fakeHost()
      const issued = await port.grantCreate(invitation(), {})
      const preview = issued.value?.preview
      expect(preview?.single_use).toBe(true)
      const expiry = issued.value?.grant.expiry
      expect(typeof expiry === 'object' ? Number(expiry.at.expires_at_ms) : 0).toBeGreaterThan(0)
      const listed = await port.grantList({ session_id: SESSION_MAIN, include_resolved: false })
      expect(listed.grants.map((each) => each.state)).toEqual(['pending'])
    })
  })
})

describe('the scripted host and packages', () => {
  it('lists only the environment it owns', async () => {
    const { port } = fakeHost()
    const installed = await port.pluginList({ environment_id: ENVIRONMENT })
    expect(installed.plugins.map((plugin) => plugin.plugin_id)).toContain('openai.codex')
    await expect(
      port.catalogueList({ environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000999' })
    ).rejects.toMatchObject({ code: 'ENVIRONMENT_UNAVAILABLE' })
  })
})

describe('the scripted host and the disclosed checks', () => {
  const RUN_GOING =
    'A run of the checks is already going, so the file you chose has not been read. It stays ' +
    'chosen: run the checks again once that run ends.'

  // As in the application, a request that would take the file held while a run is going is refused
  // before the file is taken, so the file stays held for the next run.
  it('refuses a request that would take the held file for a run that is going, and keeps the file', async () => {
    const { port, controls } = fakeHost()
    await port.chooseAuthorisedFile()
    await port.environmentCapabilitiesCheck({ environment_id: ENVIRONMENT })
    expect(controls.checkFiles).toEqual(['notes.txt'])

    await port.chooseAuthorisedFile()
    await expect(
      Promise.resolve().then(() =>
        port.environmentCapabilitiesCheck({ environment_id: ENVIRONMENT })
      )
    ).rejects.toMatchObject({ code: 'PERMISSION_DENIED', message: RUN_GOING })
    expect(await port.heldAuthorisedFile()).toEqual({
      dialog_open: false,
      file: { name: 'notes.txt' }
    })
    expect(controls.checkRuns).toHaveLength(1)
    expect(controls.checkFiles).toEqual(['notes.txt'])

    // The run ends, and the next request takes the file that stayed held.
    controls.setChecks({ state: 'current', finished_at_ms: String(Date.now()) })
    await port.environmentCapabilitiesCheck({ environment_id: ENVIRONMENT })
    expect(controls.checkFiles).toEqual(['notes.txt', 'notes.txt'])
    expect(await port.heldAuthorisedFile()).toEqual({ dialog_open: false, file: null })
  })

  it('answers a request that carries no file with the run that is going', async () => {
    const { port, controls } = fakeHost()
    await port.environmentCapabilitiesCheck({ environment_id: ENVIRONMENT })
    const again = await port.environmentCapabilitiesCheck({ environment_id: ENVIRONMENT })
    expect(again.value?.state).toBe('running')
    expect(controls.checkRuns).toHaveLength(2)
    expect(controls.checkFiles).toEqual([null, null])
  })
})
