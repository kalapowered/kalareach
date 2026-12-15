/**
 * The agent model's rules, and the control state built from what the agent's worker said.
 *
 * A composer offers an action only where the capability the host checks is usable now, the device
 * holds the right, and the binding is verified; a fact nobody has told the device is not guessed.
 * A declarative control is shown when its condition holds and hidden only while a fact it turns on
 * is unknown.
 */

import { describe, expect, it } from 'vitest'

import type {
  AgentBindingState,
  AgentInstanceSummary,
  AgentSnapshotResult,
  InstanceCapabilityRecord,
  PendingResource
} from '@kalareach/protocol'

import tieRefusals from '../../../tests/fixtures/tie-refusals.json'
import {
  actionableApprovals,
  hasUnreadRequest,
  agentEntry,
  attachOffer,
  bindingStateOf,
  COMPOSER_CAPABILITIES,
  composerInstance,
  composerOffers,
  foldWithheld,
  drawnUnder,
  hostSentence,
  invocationOf,
  liveInstance,
  targetOf,
  withheldTotal
} from '../src/model/agent'
import { controlStateOf, evaluate, visibilityOf, type Control } from '../src/model/controls'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

function instance(id: string, startedAt: string, endedAt: string | null = null): AgentInstanceSummary {
  return {
    application_instance_id: id,
    plugin_id: 'openai.codex',
    profile_id: null,
    mode: 'native_bridge',
    bypass: null,
    started_at: startedAt,
    ended_at: endedAt,
    refusal: null
  }
}

function binding(over: Partial<AgentBindingState> = {}): AgentBindingState {
  return {
    binding_revision: '4',
    thread_id: 'thread-7',
    turn_id: 'turn-9',
    profile_id: null,
    mode: 'native_bridge',
    rich_mutations_suspended: false,
    suspension_reason: null,
    ...over
  }
}

function record(
  capability: string,
  state: InstanceCapabilityRecord['state'] = 'qualified_available',
  reason: string | null = null
): InstanceCapabilityRecord {
  return {
    capability_id: capability,
    capability_version: '1',
    application_instance_id: 'i-1',
    identity: {
      binary_digest: null,
      binding_id: null,
      binding_revision: '4',
      desktop_generation: null,
      os_permission_held: null,
      package_digest: null,
      plugin_id: 'openai.codex',
      profile_id: null,
      publisher_id: null,
      qualification_profile_digest: null,
      schema_version: null
    },
    revision: '1',
    state,
    source: 'live_binding',
    invalidated_by: [],
    disabled_reason: reason,
    observed_at: '0'
  }
}

/** Every composer capability usable now, and any the test names in another state. */
function capabilities(
  over: Readonly<Record<string, InstanceCapabilityRecord>> = {}
): ReadonlyMap<string, InstanceCapabilityRecord> {
  const records = new Map<string, InstanceCapabilityRecord>()
  for (const capability of Object.values(COMPOSER_CAPABILITIES)) {
    records.set(capability, record(capability))
  }
  for (const [capability, each] of Object.entries(over)) records.set(capability, each)
  return records
}

const EVERY_RIGHT = new Set([
  'agent.prompt',
  'agent.cancel',
  'agent.approval.respond',
  'files.upload'
])

function part(over: Partial<AgentSnapshotResult>): AgentSnapshotResult {
  return {
    binding: binding(),
    entries: [],
    continuation: null,
    history_gap: false,
    withheld_entries: '0',
    ...over
  }
}

describe('the live instance (KR-REQ-11.03)', () => {
  it('is the one started last of those that have not ended', () => {
    const chosen = liveInstance([
      instance('a', '100'),
      instance('b', '300', '400'),
      instance('c', '200')
    ])
    expect(chosen?.application_instance_id).toBe('c')
  })

  it('compares start times as counters', () => {
    const chosen = liveInstance([
      instance('a', '9007199254740993'),
      instance('b', '9007199254740992')
    ])
    expect(chosen?.application_instance_id).toBe('a')
  })

  it('is none when every instance has ended', () => {
    expect(liveInstance([instance('a', '1', '2')])).toBeNull()
    expect(liveInstance([])).toBeNull()
  })

  it('is named with the binding revision the person saw in every mutation', () => {
    expect(targetOf(SESSION, 'i-1', binding({ binding_revision: '12' }))).toEqual({
      subject: { session_id: SESSION, application_instance_id: 'i-1' },
      binding_revision: '12'
    })
  })
})

describe('what the composer offers (KR-REQ-13.12, 11.03)', () => {
  it('offers every action when the capability, the right and the binding allow it', () => {
    const offers = composerOffers({
      known: true,
      instance: null,
      binding: binding(),
      capabilities: capabilities(),
      rights: EVERY_RIGHT
    })
    for (const offer of Object.values(offers)) expect(offer).toEqual({ offered: true, reason: null })
  })

  it('offers nothing before the capability records are read', () => {
    const offers = composerOffers({ known: true, instance: null, binding: binding(), capabilities: null, rights: EVERY_RIGHT })
    for (const offer of Object.values(offers)) expect(offer.offered).toBe(false)
  })

  it('offers nothing while no agent is running, and claims none before the agent is read', () => {
    const none = composerOffers({
      known: true,
      instance: null,
      binding: null,
      capabilities: capabilities(),
      rights: EVERY_RIGHT
    })
    expect(none.submit.reason).toBe('No agent is running in this session.')
    const unread = composerOffers({ known: false, instance: null, binding: null, capabilities: null, rights: null })
    expect(unread.submit).toEqual({ offered: false, reason: 'Reading this session’s agent…' })
  })

  it('says the sentence a view passes where no binding stands, for every action, and offers nothing', () => {
    const words = 'Messages from the phone do not reach this session. Use the Terminal tab.'
    const said = composerOffers({
      known: true,
      instance: null,
      binding: null,
      capabilities: capabilities(),
      rights: EVERY_RIGHT,
      noBindingReason: words
    })
    for (const offer of Object.values(said)) expect(offer).toEqual({ offered: false, reason: words })
    // A binding that stands is judged as before: the sentence is for no binding alone.
    const bound = composerOffers({
      known: true,
      instance: null,
      binding: binding(),
      capabilities: capabilities(),
      rights: EVERY_RIGHT,
      noBindingReason: words
    })
    expect(bound.submit.reason).not.toBe(words)
    // The agent is not read yet: that is said first, whatever sentence is passed.
    const unread = composerOffers({
      known: false,
      instance: null,
      binding: null,
      capabilities: null,
      rights: null,
      noBindingReason: words
    })
    expect(unread.submit).toEqual({ offered: false, reason: 'Reading this session’s agent…' })
  })

  it('offers nothing while the binding is unverified, in the host’s words where it gave any', () => {
    const suspended = composerOffers({
      known: true,
      instance: null,
      binding: binding({
        rich_mutations_suspended: true,
        suspension_reason: 'The conversation changed outside this host.'
      }),
      capabilities: capabilities(),
      rights: EVERY_RIGHT
    })
    expect(suspended.submit).toEqual({
      offered: false,
      reason: 'The conversation changed outside this host.'
    })
    const silent = composerOffers({
      known: true,
      instance: null,
      binding: binding({ rich_mutations_suspended: true }),
      capabilities: capabilities(),
      rights: EVERY_RIGHT
    })
    expect(silent.queue.reason).toContain('The terminal still works.')
  })

  it('offers steering and interrupting only while a turn is running', () => {
    const idle = composerOffers({
      known: true,
      instance: null,
      binding: binding({ turn_id: null }),
      capabilities: capabilities(),
      rights: EVERY_RIGHT
    })
    expect(idle.submit.offered).toBe(true)
    expect(idle.steer).toEqual({ offered: false, reason: 'The agent is not running a turn.' })
    expect(idle.interrupt.offered).toBe(false)
  })

  it('offers queueing and steering only where the upstream does, in its own words', () => {
    const offers = composerOffers({
      known: true,
      instance: null,
      binding: binding(),
      capabilities: capabilities({
        'agent.prompt.queue': record('agent.prompt.queue', 'incompatible', 'This upstream has no queue.')
      }),
      rights: EVERY_RIGHT
    })
    expect(offers.queue).toEqual({ offered: false, reason: 'This upstream has no queue.' })
    expect(offers.steer.offered).toBe(true)
  })

  it('offers nothing this device was not granted, and nothing before it is told what it may do', () => {
    const viewer = composerOffers({
      known: true,
      instance: null,
      binding: binding(),
      capabilities: capabilities(),
      rights: new Set(['session.view'])
    })
    expect(viewer).toEqual({
      submit: { offered: false, reason: 'This device needs permission to send messages.' },
      queue: { offered: false, reason: 'This device needs permission to queue messages.' },
      steer: { offered: false, reason: 'This device needs permission to steer the current turn.' },
      interrupt: { offered: false, reason: 'This device needs permission to stop the current turn.' },
      answer: { offered: false, reason: 'This device needs permission to respond to approval requests.' }
    })
    const untold = composerOffers({
      known: true,
      instance: null,
      binding: binding(),
      capabilities: capabilities(),
      rights: null
    })
    for (const offer of Object.values(untold)) {
      expect(offer).toEqual({
        offered: false,
        reason: 'This device does not know yet what it may do here.'
      })
    }
  })
})

describe('whether a file is offered (KR-REQ-13.12, 13.14)', () => {
  const held = { connected: true, paired: false, rights: EVERY_RIGHT }

  it('is offered to a connection to the host on this computer that holds the rights, with no agent capability', () => {
    expect(attachOffer(held)).toEqual({ offered: true, reason: null })
  })

  it('is not offered over a host this device is paired with, which takes no file from it', () => {
    const paired = attachOffer({ ...held, paired: true })
    expect(paired.offered).toBe(false)
    expect(paired.reason).toMatch(/takes no file/)
  })

  it('is not offered without contact, without both rights, or before the rights are known', () => {
    expect(attachOffer({ ...held, connected: false }).offered).toBe(false)
    const denied = { offered: false, reason: 'This device needs permission to attach files.' }
    expect(attachOffer({ ...held, rights: new Set(['agent.prompt']) })).toEqual(denied)
    expect(attachOffer({ ...held, rights: new Set(['files.upload']) })).toEqual(denied)
    expect(attachOffer({ ...held, rights: null })).toEqual({
      offered: false,
      reason: 'This device does not know yet what it may do here.'
    })
  })
})

describe('the requests a person can answer (KR-REQ-11.26)', () => {
  function resource(over: Partial<PendingResource>): PendingResource {
    return {
      resource_id: 'r-1',
      application_instance_id: 'i-1',
      request: { connection: '1', upstream: '"req-1"' },
      kind: 'approval',
      method: 'execCommandApproval',
      classification: { class: 'mutation', declared: true },
      source_generation: '1',
      state: 'pending',
      durability: 'durable',
      deadline_ms: null,
      recorded_at: '0',
      interpretation_verified: true,
      ...over
    }
  }

  // KR-REQ-11.33: the page offers no approval whose interpretation no granted decoder verified. This
  // shows the page's list only; the host's refusal of an answer to such a request is not shown here.
  it('are the pending approvals a granted decoder verified', () => {
    const answerable = actionableApprovals([
      resource({ resource_id: 'verified' }),
      resource({ resource_id: 'opaque', interpretation_verified: false }),
      resource({ resource_id: 'resolved', state: 'resolved' }),
      resource({ resource_id: 'call', kind: 'reverse_rpc' }),
      resource({ resource_id: 'other', application_instance_id: 'i-2' })
    ])
    expect(answerable.map((each) => each.resource_id)).toEqual(['verified', 'other'])
    expect(
      actionableApprovals([resource({}), resource({ application_instance_id: 'i-2' })], 'i-2')
    ).toHaveLength(1)
  })

  it('leave a pending request nothing has read, of this instance, to the terminal', () => {
    const unread = (over: Partial<PendingResource>) =>
      resource({ kind: 'reverse_rpc', interpretation_verified: false, ...over })
    expect(hasUnreadRequest([unread({})], 'i-1')).toBe(true)
    // An approval that was verified is answered here, and a resolved one is not waiting.
    expect(hasUnreadRequest([resource({})], 'i-1')).toBe(false)
    expect(hasUnreadRequest([unread({ state: 'resolved' })], 'i-1')).toBe(false)
    expect(hasUnreadRequest([unread({ state: 'uncertain' })], 'i-1')).toBe(false)
    // One of another instance is that instance's, and an action the host prepared is not a request.
    expect(hasUnreadRequest([unread({ application_instance_id: 'i-2' })], 'i-1')).toBe(false)
    expect(hasUnreadRequest([unread({ kind: 'upstream_action' })], 'i-1')).toBe(false)
    expect(hasUnreadRequest([], 'i-1')).toBe(false)
    expect(hasUnreadRequest([unread({})], null)).toBe(false)
    expect(hasUnreadRequest([resource({}), unread({ resource_id: 'later' })], 'i-1')).toBe(true)
  })

  it('make the binding one that waits on a person, and an unverified binding is unknown', () => {
    expect(bindingStateOf(binding(), true)).toBe('awaiting_person')
    expect(bindingStateOf(binding(), false)).toBe('upstream_busy')
    expect(bindingStateOf(binding({ turn_id: null }), false)).toBe('bound')
    expect(bindingStateOf(binding({ rich_mutations_suspended: true }), true)).toBeNull()
    expect(bindingStateOf(null, false)).toBeNull()
  })
})

describe('an entry of the history (KR-REQ-13.15)', () => {
  it('keeps its identity across reads, and a copy carrying more text is the newer', () => {
    const cut = agentEntry('i-1', {
      node: '7',
      kind: 'message',
      text: 'The start',
      omitted_text_bytes: '10',
      observed_at: '0',
      binding_revision: '1',
      turn_id: null
    })
    const whole = agentEntry('i-1', {
      node: '7',
      kind: 'message',
      text: 'The start and the rest',
      omitted_text_bytes: '0',
      observed_at: '0',
      binding_revision: '1',
      turn_id: null
    })
    expect(cut.id).toBe(whole.id)
    expect(BigInt(whole.revision)).toBeGreaterThan(BigInt(cut.revision))
    // Bytes, not characters: a non-ASCII character is more than one.
    expect(
      agentEntry('i-1', {
        node: '1',
        kind: 'message',
        text: 'é',
        omitted_text_bytes: '0',
        observed_at: '0',
        binding_revision: '1',
        turn_id: null
      }).revision
    ).toBe('2')
  })
})

describe('what the host withheld, counted once (KR-REQ-25.25)', () => {
  /** A part carrying the entries numbered `nodes`, and what it withheld in its range. */
  function carrying(nodes: readonly number[], withheld: number, next: number | null = null) {
    return part({
      entries: nodes.map((node) => ({
        node: String(node),
        kind: 'message',
        text: String(node),
        omitted_text_bytes: '0',
        observed_at: '0',
        binding_revision: '1',
        turn_id: null
      })),
      withheld_entries: String(withheld),
      continuation:
        next === null
          ? null
          : { limit: 'nodes', limit_value: '40', from_node: String(next), nodes: '40', bytes: '0' }
    })
  }
  const total = (count: ReturnType<typeof foldWithheld>) => withheldTotal(new Map([['i-1', count]]))

  it('counts a range read again once, and keeps what it counted before a shown entry', () => {
    // The first read shows nothing and withholds two; the next reads the same range again.
    let count = foldWithheld(undefined, null, [carrying([], 2)])
    expect(total(count)).toBe(2)
    count = foldWithheld(count, null, [carrying([], 2)])
    expect(total(count)).toBe(2)
    // An entry arrives: the read that finds it reads on from after it, and nothing is withheld
    // there, so the two it withheld before it stay counted, once.
    count = foldWithheld(count, null, [carrying([3], 2), carrying([], 0)])
    expect(count).toEqual({ settled: 2, tail: { from: '4', count: 0 } })
    count = foldWithheld(count, '4', [carrying([], 0)])
    expect(total(count)).toBe(2)
  })

  it('counts an entry withheld after a shown one once, whatever order the filter works in', () => {
    // Entry 1 is shown and entry 2 withheld: the read of 1 counts 2, and so does the read from 2.
    let count = foldWithheld(undefined, null, [carrying([1], 1), carrying([], 1)])
    expect(total(count)).toBe(1)
    count = foldWithheld(count, '2', [carrying([], 1)])
    expect(total(count)).toBe(1)
    // Entry 3 is shown after it: the one withheld before it is counted once.
    count = foldWithheld(count, '2', [carrying([3], 1), carrying([], 0)])
    expect(total(count)).toBe(1)
  })

  it('adds a part that stopped at a limit, whose range no later part covers', () => {
    const count = foldWithheld(undefined, null, [carrying([1], 3, 44), carrying([], 1)])
    expect(count).toEqual({ settled: 3, tail: { from: '44', count: 1 } })
    expect(withheldTotal(new Map([['i-1', count], ['i-2', { settled: 2, tail: null }]]))).toBe(6)
  })

  it('settles a read the bound cut short against the next one, which starts after it', () => {
    // The read ended at the bound on a part that found entry 5 and counted two beyond it.
    let count = foldWithheld(undefined, null, [carrying([5], 3)])
    expect(count).toEqual({ settled: 0, tail: { from: null, count: 3 } })
    // The next read starts after entry 5 and finds the two: the one before entry 5 is kept.
    count = foldWithheld(count, '6', [carrying([], 2)])
    expect(count).toEqual({ settled: 1, tail: { from: '6', count: 2 } })
    expect(total(count)).toBe(3)
  })
})

describe('the control state, from what the worker said (KR-REQ-11.48)', () => {
  const facts = {
    capabilities: capabilities({ 'agent.steer': record('agent.steer', 'incompatible') }),
    rights: ['agent.prompt'],
    bindingState: 'upstream_busy',
    waitingOnPerson: true,
    presentNodes: new Set(['n-1']),
    compact: false
  }

  it('answers each fact it was told, and only those', () => {
    const state = controlStateOf(facts)
    expect(evaluate({ op: 'capability', capability: 'agent.prompt', state: 'qualified_available' }, state)).toBe('true')
    expect(evaluate({ op: 'capability', capability: 'agent.steer', state: 'qualified_available' }, state)).toBe('false')
    expect(evaluate({ op: 'capability', capability: 'files.read', state: 'qualified_available' }, state)).toBe('unknown')
    expect(evaluate({ op: 'grant', right: 'agent.prompt' }, state)).toBe('true')
    expect(evaluate({ op: 'grant', right: 'agent.cancel' }, state)).toBe('false')
    expect(evaluate({ op: 'binding', state: 'upstream_busy' }, state)).toBe('true')
    expect(evaluate({ op: 'flag', flag: 'pending_approval' }, state)).toBe('true')
    expect(evaluate({ op: 'flag', flag: 'draft_not_empty' }, state)).toBe('unknown')
    expect(evaluate({ op: 'flag', flag: 'compact_layout' }, state)).toBe('false')
    expect(evaluate({ op: 'flag', flag: 'holds_input_lease' }, state)).toBe('unknown')
    expect(evaluate({ op: 'node_present', node_id: 'n-1' }, state)).toBe('true')
  })

  it('leaves unknown what nobody has said', () => {
    const state = controlStateOf({
      ...facts,
      capabilities: null,
      rights: null,
      bindingState: null,
      waitingOnPerson: null
    })
    expect(evaluate({ op: 'grant', right: 'agent.prompt' }, state)).toBe('unknown')
    expect(evaluate({ op: 'binding', state: 'bound' }, state)).toBe('unknown')
    expect(evaluate({ op: 'flag', flag: 'pending_approval' }, state)).toBe('unknown')
    expect(
      evaluate({ op: 'capability', capability: 'agent.prompt', state: 'qualified_available' }, state)
    ).toBe('unknown')
  })

  it('shows a conditional control once its condition holds, and hides it while it is unknown', () => {
    const control: Control = {
      id: 'c-1',
      revision: '1',
      label: 'Stop the turn',
      accessible_description: 'Stops the turn the agent is running.',
      action_id: 'stop',
      visible_when: {
        op: 'all',
        terms: [
          { op: 'binding', state: 'upstream_busy' },
          { op: 'grant', right: 'agent.prompt' }
        ]
      }
    }
    expect(visibilityOf(control, controlStateOf(facts)).kind).toBe('shown')
    expect(
      visibilityOf(control, controlStateOf({ ...facts, bindingState: null, rights: null }))
    ).toEqual({ kind: 'hidden', because: 'this client does not know whether its condition is met' })
  })
})

describe("a package's control asks the host for its action only when it can (KR-REQ-13.14)", () => {
  // The call a click makes, and the input a form takes, are keyed in the conversation's own cases;
  // what only the model decides is when it asks nothing of the host.
  const refresh: Control = {
    id: 'c-2',
    revision: '1',
    label: 'Refresh',
    accessible_description: 'Reads the thread again.',
    action_id: 'thread.refresh',
    parameters: { parameters: [] }
  }
  const live = instance('i-1', '10')
  const here = drawnUnder(live, binding())
  const because = (call: ReturnType<typeof invocationOf>) =>
    call.kind === 'cannot' ? call.because : null

  it('asks nothing of the host while the agent is unread or its input is unknown', () => {
    expect(because(invocationOf(refresh, SESSION, null, binding(), here, null))).toContain(
      'no agent it can call'
    )
    expect(because(invocationOf(refresh, SESSION, live, null, here, null))).toContain(
      'no agent it can call'
    )
    expect(because(invocationOf(refresh, SESSION, live, binding(), null, null))).toContain(
      'before the agent was read'
    )
    expect(
      because(invocationOf({ ...refresh, parameters: undefined }, SESSION, live, binding(), here, null))
    ).toContain('cannot tell what this action takes')
  })

  it('asks nothing of the host for a control drawn under another package', () => {
    // The page keys the other differences (another instance, a moved revision) through its view.
    const drawn = drawnUnder({ ...live, plugin_id: 'other.package' }, binding())
    expect(because(invocationOf(refresh, SESSION, live, binding(), drawn, null))).toContain(
      'conversation moved'
    )
    expect(invocationOf(refresh, SESSION, live, binding(), here, null).kind).toBe('call')
  })
})

describe('a control says why it asks nothing of an agent no package is bound to (KR-REQ-12.23)', () => {
  const refresh: Control = {
    id: 'c-2',
    revision: '1',
    label: 'Refresh',
    accessible_description: 'Reads the thread again.',
    action_id: 'thread.refresh',
    parameters: { parameters: [] }
  }
  // The refusals of an instance that two or three packages of different publishers recognise
  // equally well: no package is bound then, and the words say what each makes of the program's
  // version. They are read from `tests/fixtures/tie-refusals.json`, the file the worker's own case
  // holds the host's words to, so these cases show how the page presents the host's text; they do
  // not run the host.
  const TIE = tieRefusals.ties.two_publishers.refusal
  const TIE_OF_THREE = tieRefusals.ties.three_publishers.refusal
  // The refusal of an adopted program that a package is bound to: the host's `ADOPTED_REFUSAL`,
  // written out here.
  const ADOPTED =
    'it was not launched through the integration, so no registration names it and none of its bridges is admitted'
  const adopted = (over: Partial<AgentInstanceSummary>): AgentInstanceSummary => ({
    ...instance('i-1', '10'),
    mode: 'native_terminal',
    ...over
  })
  const pressed = (agent: AgentInstanceSummary) =>
    invocationOf(refresh, SESSION, agent, binding(), drawnUnder(agent, binding()), null)
  const because = (call: ReturnType<typeof invocationOf>) =>
    call.kind === 'cannot' ? call.because : null

  it("tells a tie in the host's own words, which name the packages", () => {
    expect(because(pressed(adopted({ plugin_id: null, refusal: TIE })))).toBe(
      `No package is bound to this agent. The host says ${TIE}.`
    )
  })

  it("tells a tie of three packages in the host's own words, which name all three", () => {
    expect(because(pressed(adopted({ plugin_id: null, refusal: TIE_OF_THREE })))).toBe(
      `No package is bound to this agent. The host says ${TIE_OF_THREE}.`
    )
  })

  it('tells an agent no package recognised that the host said nothing of', () => {
    expect(because(pressed(adopted({ plugin_id: null, refusal: null })))).toBe(
      'No package recognised this agent.'
    )
  })

  it('calls the package an adopted agent is bound to, whatever its adoption refuses', () => {
    const call = pressed(adopted({ refusal: ADOPTED }))
    expect(call.kind).toBe('call')
    expect(call.kind === 'call' ? call.params.plugin_id : null).toBe('openai.codex')
  })

  describe("and the composer's actions say it in the same words", () => {
    const offered = (agent: AgentInstanceSummary, held: AgentBindingState | null) =>
      composerOffers({
        known: true,
        instance: agent,
        binding: held,
        capabilities: capabilities(),
        rights: EVERY_RIGHT
      })

    it("offers nothing to a tie and gives the host's own words, whether or not a binding was read", () => {
      const tied = adopted({ plugin_id: null, refusal: TIE })
      const words = `No package is bound to this agent. The host says ${TIE}.`
      for (const held of [null, binding()]) {
        for (const offer of Object.values(offered(tied, held))) {
          expect(offer).toEqual({ offered: false, reason: words })
        }
      }
      expect(because(pressed(tied))).toBe(words)
    })

    it('says no package recognised an agent that the host said nothing of', () => {
      for (const offer of Object.values(offered(adopted({ plugin_id: null, refusal: null }), null))) {
        expect(offer).toEqual({ offered: false, reason: 'No package recognised this agent.' })
      }
    })

    it('offers what an agent its package is bound to may do, whatever its adoption refuses', () => {
      for (const offer of Object.values(offered(adopted({ refusal: ADOPTED }), binding()))) {
        expect(offer).toEqual({ offered: true, reason: null })
      }
    })
  })
})

describe('the instance the composer speaks to (KR-REQ-12.23)', () => {
  it('is the instance the session reads, from the instances it lists', () => {
    const listed = [instance('a', '1'), instance('b', '2')]
    expect(composerInstance(listed, 'b')?.application_instance_id).toBe('b')
    expect(composerInstance(listed, 'c')).toBeNull()
    expect(composerInstance(listed, null)).toBeNull()
    expect(composerInstance(null, 'a')).toBeNull()
  })
})

describe('a reason the host gives, shown as a sentence', () => {
  it('starts with a capital letter and ends with a full stop', () => {
    expect(hostSentence('the terminal’s conversation is not read, so the thread is unknown')).toBe(
      'The terminal’s conversation is not read, so the thread is unknown.'
    )
  })

  it('leaves a sentence that is whole as it is, whatever mark ends it', () => {
    expect(hostSentence('The conversation changed outside this host.')).toBe(
      'The conversation changed outside this host.'
    )
    expect(hostSentence('Is the channel on?')).toBe('Is the channel on?')
  })

  it('says nothing for a reason that has no words', () => {
    expect(hostSentence('  ')).toBe('')
  })

  it('keeps the case of a method name that starts the reason', () => {
    expect(hostSentence('thread/x is not a request this host classifies')).toBe(
      'thread/x is not a request this host classifies.'
    )
    expect(hostSentence('item/commandExecution/requestApproval is not classified')).toBe(
      'item/commandExecution/requestApproval is not classified.'
    )
  })

  it('keeps the case of a method name that has no punctuation', () => {
    const reason = 'is not classified by this connector’s table, so what the terminal asked for is unknown'
    expect(hostSentence(`ping ${reason}`)).toBe(`ping ${reason}.`)
    expect(hostSentence(`initialize ${reason}`)).toBe(`initialize ${reason}.`)
    expect(hostSentence(`shutdown ${reason}.`)).toBe(`shutdown ${reason}.`)
    // A clause the host worded for its log is still raised.
    expect(hostSentence('storage is back and the records it missed are being written')).toBe(
      'Storage is back and the records it missed are being written.'
    )
    expect(hostSentence('nothing is classified here')).toBe('Nothing is classified here.')
    expect(hostSentence('storage is not available')).toBe('Storage is not available.')
  })

  it('is what an offer gives for a suspension the host worded as a clause', () => {
    const offers = composerOffers({
      known: true,
      instance: null,
      binding: binding({
        rich_mutations_suspended: true,
        suspension_reason: 'the stream does not say which conversation it is in'
      }),
      capabilities: capabilities(),
      rights: EVERY_RIGHT
    })
    expect(offers.answer.reason).toBe('The stream does not say which conversation it is in.')
  })
})
