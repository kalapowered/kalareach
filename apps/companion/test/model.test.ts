/**
 * The model's own rules, without a screen in front of them.
 *
 * Each of these is a sentence from the specification, written as an assertion.
 */

import { describe, expect, it, vi } from 'vitest'

import type { AttachmentSummary, PresentationReason } from '@kalareach/protocol'

import {
  applyNode,
  applyNodes,
  emptyConversation,
  type ConversationState,
  isNewer,
  setFollowing,
  visibleNodes,
  WINDOW_SIZE
} from '../src/model/conversation'
import { FrameBatcher } from '../src/model/frame'
import {
  adoptFirstTarget,
  againstCurrent,
  connectionLost,
  edit,
  notSubmittableBecause,
  rebind,
  retarget,
  startDraft,
  submittable
} from '../src/model/drafts'
import {
  describeState,
  failed,
  outWhileLost,
  queued,
  reconnectBanner,
  sendOutcomeOf,
  sent,
  settled,
  stateOfReceipt,
  unresolved,
  wasRefused
} from '../src/model/receipts'
import { type ControlState, evaluate, isRendered, visibilityOf } from '../src/model/controls'
import { leftBlankOnPhone, stretchesOf, styleOf } from '../src/terminal/cells'
import { copiedText, drawableText, placedCursor, placedPieces, REPLACEMENT } from '../src/terminal/frame'
import {
  aboveLive,
  placeOf,
  describeProvenance,
  PRESENTATION_REASONS,
  presentationOf,
  routeWheel,
  warningsOf,
  wheelWords,
  zoomBy,
  ZOOM_STEPS
} from '../src/terminal/modes'
import { terminalScreen } from '../src/host/fake'
import { projectEndpoint, rubberband, shouldDismiss, stepSpring } from '../src/motion'
import { failureMessage } from '../src/host/port'
// The protocol crate's source, as text: the sentences the host gives each presentation reason.
import attachmentSource from '../../../crates/kr-protocol/src/attachment.rs?raw'

/** An item with an identity, a revision and some text: all the conversation's rules look at. */
interface Item {
  readonly id: string
  readonly revision: string
  readonly body: { readonly text: string }
}

function node(id: string, revision: string, text = id): Item {
  return { id, revision, body: { text } }
}

const empty = (): ConversationState<Item> => emptyConversation<Item>()

describe('the conversation', () => {
  it('replaces a node with the same identity rather than adding one', () => {
    let state = applyNode(empty(), node('a', '1', 'first'))
    state = applyNode(state, node('a', '2', 'second'))
    expect(state.nodes).toHaveLength(1)
    expect(state.nodes[0].body.text).toBe('second')
  })

  it('ignores a revision that is not newer, so an out-of-order delivery does not go backwards', () => {
    let state = applyNode(empty(), node('a', '5', 'current'))
    state = applyNode(state, node('a', '4', 'stale'))
    expect(state.nodes[0].body.text).toBe('current')
  })

  it('compares revisions as counters even when they are longer than a safe integer', () => {
    expect(isNewer('10', '9')).toBe(true)
    expect(isNewer('9', '10')).toBe(false)
    expect(isNewer('9007199254740993', '9007199254740992')).toBe(true)
  })

  it('renders a bounded window however long the conversation is', () => {
    const many = Array.from({ length: 5_000 }, (_, index) => node(`n${index}`, '1'))
    const state = applyNodes(empty(), many)
    expect(state.nodes).toHaveLength(5_000)
    expect(visibleNodes(state).length).toBeLessThanOrEqual(WINDOW_SIZE + 40)
  })

  it('follows the live end only while the view is at it', () => {
    let state = applyNodes(
      empty(),
      Array.from({ length: 300 }, (_, index) => node(`n${index}`, '1'))
    )
    const followingStart = state.windowStart
    state = setFollowing(state, false)
    state = applyNode(state, node('later', '1'))
    expect(state.windowStart).toBe(followingStart)

    state = setFollowing(state, true)
    state = applyNode(state, node('later-still', '1'))
    expect(state.windowStart).toBeGreaterThan(followingStart)
  })
})

describe('batching per animation frame', () => {
  it('publishes many events as one batch', () => {
    const flushed: number[] = []
    let scheduled: (() => void) | null = null
    const batcher = new FrameBatcher<number>(
      (batch) => {
        flushed.push(batch.length)
      },
      (run) => {
        scheduled = run
      }
    )

    for (let index = 0; index < 40; index += 1) batcher.push(index)
    expect(flushed).toHaveLength(0)
    expect(batcher.pending).toBe(40)

    scheduled!()
    expect(flushed).toEqual([40])
    expect(batcher.frames).toBe(1)
    expect(batcher.published).toBe(40)
  })

  it('puts what arrives during a flush into the next frame rather than dropping it', () => {
    const batches: number[][] = []
    const scheduled: (() => void)[] = []
    const batcher: FrameBatcher<number> = new FrameBatcher<number>(
      (batch) => {
        batches.push([...batch])
        if (batches.length === 1) batcher.push(99)
      },
      (run) => {
        scheduled.push(run)
      }
    )

    batcher.push(1)
    scheduled[0]()
    expect(batches).toEqual([[1]])
    scheduled[1]()
    expect(batches).toEqual([[1], [99]])
  })
})

describe('what the person sent', () => {
  it('maps every receipt state, and never rounds an unknown outcome up', () => {
    expect(stateOfReceipt({ state: 'received' } as never)).toBe('sent')
    expect(stateOfReceipt({ state: 'accepted' } as never)).toBe('sent')
    expect(stateOfReceipt({ state: 'dispatching' } as never)).toBe('sent')
    expect(stateOfReceipt({ state: 'applied' } as never)).toBe('applied')
    expect(stateOfReceipt({ state: 'refused' } as never)).toBe('refused')
    expect(stateOfReceipt({ state: 'rejected' } as never)).toBe('rejected')
    expect(stateOfReceipt({ state: 'unknown' } as never)).toBe('unknown')
  })

  // KR-REQ-13.15: what the person sent is queued, sent and applied as three different states.
  it('moves one submission through queued, sent and applied', () => {
    let submission = queued('s1', 'hello', 0)
    expect(submission.state).toBe('queued')
    submission = sent(submission, 'a1')
    expect(submission.state).toBe('sent')
    submission = settled(submission, {
      action_id: 'a1',
      state: 'applied',
      error: null
    } as never)
    expect(submission.state).toBe('applied')
    expect(describeState(submission.state)).toBe('Applied')
  })

  it('leaves an unconfirmed outcome unknown rather than calling it a failure', () => {
    const submission = failed(queued('s1', 'hello', 0), {
      code: 'OUTCOME_UNKNOWN',
      message: 'the connection ended after the request was sent',
      retry: 'outcome_unknown'
    })
    expect(submission.state).toBe('unknown')
    expect(unresolved([submission])).toHaveLength(1)
  })

  // A host's answer to a send is a definite word, a refusal for now, or an outcome it cannot
  // establish, and only the first is called a refusal.
  it('calls a refusal for now not taken, and only a definite word refused', () => {
    const base = queued('s1', 'hello', 0)
    const forNow = failed(base, {
      code: 'RESOURCE_UNAVAILABLE',
      message: 'the authority this request was decided under changed; ask again',
      retry: 'transient'
    })
    expect(forNow.state).toBe('not_taken')
    expect(describeState(forNow.state)).toBe('Not taken for now')
    expect(wasRefused(forNow.state)).toBe(true)
    expect(sendOutcomeOf(forNow.state)).toBe('refused')
    // It is not waiting for a receipt, so the reconnect banner does not count it.
    expect(unresolved([forNow])).toHaveLength(0)

    const definite = failed(base, {
      code: 'PERMISSION_DENIED',
      message: 'this device may not',
      retry: 'configuration_change'
    })
    expect(definite.state).toBe('refused')
    // A failure that is not a host's names no category, and is read as a definite word.
    expect(failed(base, { code: 'REQUEST_FAILED', message: 'no', retry: null }).state).toBe(
      'refused'
    )

    const unknown = failed(base, {
      code: 'OUTCOME_UNKNOWN',
      message: 'the connection ended after the request was sent',
      retry: 'outcome_unknown'
    })
    expect(unknown.state).toBe('unknown')
    expect(unresolved([unknown])).toHaveLength(1)
    expect(forNow.error).toEqual({
      code: 'RESOURCE_UNAVAILABLE',
      message: 'the authority this request was decided under changed; ask again'
    })
  })

  it('never lets the reconnect banner imply success', () => {
    const pending = [sent(queued('s1', 'hello', 0), 'a1')]

    const disconnected = reconnectBanner(false, pending)
    expect(disconnected?.detail).toMatch(/no confirmed outcome/)
    expect(disconnected?.detail).not.toMatch(/succeeded|applied|done/i)

    const reconnected = reconnectBanner(true, pending, null, false, outWhileLost(new Set(), false, pending))
    expect(reconnected?.title).toBe('Connected again')
    expect(reconnected?.detail).toMatch(/still waiting for a receipt/)

    expect(reconnectBanner(true, [])).toBeNull()
  })

  describe('what the connection coming back speaks of', () => {
    const lostWhileOut = [sent(queued('s1', 'hello', 0), 'a1')]
    const onItsWay = [sent(queued('s2', 'next', 1), 'a2')]

    it('says nothing of a send that is on its way over a connection that was never lost', () => {
      expect(reconnectBanner(true, onItsWay, null, true, outWhileLost(new Set(), true, onItsWay))).toBeNull()
      expect(reconnectBanner(true, onItsWay, null, true, outWhileLost(new Set(), null, onItsWay))).toBeNull()
      expect(outWhileLost(new Set(), true, onItsWay).size).toBe(0)
    })

    it('says it once, with the count, for a send that was out while the connection was lost', () => {
      const out = outWhileLost(new Set(), false, lostWhileOut)
      const back = reconnectBanner(true, lostWhileOut, null, true, out)
      expect(back?.title).toBe('Connected again')
      expect(back?.detail).toBe(
        '1 action is still waiting for a receipt. The connection coming back is not an outcome.'
      )
      // The same answer on the next render, and the same set held: nothing is added by being up.
      expect(outWhileLost(out, true, lostWhileOut)).toBe(out)
      expect(reconnectBanner(true, lostWhileOut, null, true, out)).toEqual(back)
    })

    it('counts the send that was out through the loss and not the one made after it came back', () => {
      const out = outWhileLost(new Set(), false, lostWhileOut)
      const both = [...lostWhileOut, ...onItsWay]
      expect(outWhileLost(out, true, both)).toBe(out)
      expect(reconnectBanner(true, both, null, true, out)?.detail).toMatch(/^1 action is still waiting/)
    })

    it('stops speaking once the send that was out has its receipt', () => {
      const out = outWhileLost(new Set(), false, lostWhileOut)
      const done = lostWhileOut.map((each) => ({ ...each, state: 'applied' as const }))
      expect(reconnectBanner(true, done, null, true, out)).toBeNull()
    })

    it('adds a send made while the connection stays lost, and each loss adds what is out then', () => {
      const first = outWhileLost(new Set(), false, lostWhileOut)
      const second = outWhileLost(first, false, [...lostWhileOut, ...onItsWay])
      expect([...second]).toEqual(['s1', 's2'])
      expect(reconnectBanner(true, [...lostWhileOut, ...onItsWay], null, true, second)?.detail).toMatch(
        /^2 actions are still waiting/
      )
    })
  })

  it('says nothing about contact before anything has answered whether there is any', () => {
    const pending = [sent(queued('s1', 'hello', 0), 'a1')]
    expect(reconnectBanner(null, pending)).toBeNull()
    expect(reconnectBanner(null, [])).toBeNull()
  })

  describe('the next step in the reconnect banner', () => {
    const waiting = [sent(queued('s1', 'hello', 0), 'a1')]
    const step = 'Check that the computer is on and online. To find the cause, run kr doctor on that computer.'
    const first = 'Its processes may still be running.'
    const counted = '1 action has no confirmed outcome. Their processes may still be running.'

    it('names it when the connection to the host is down and the caller asks for it', () => {
      expect(reconnectBanner(false, [], null, true)?.detail).toBe(`${first} ${step}`)
      expect(reconnectBanner(false, waiting, null, true)?.detail).toBe(`${counted} ${step}`)
      expect(reconnectBanner(false, [], null, true)?.title).toBe('Not in contact with this host')
    })

    it('keeps the words it had for a caller that does not ask for it', () => {
      expect(reconnectBanner(false, [])?.detail).toBe(`${first} Nothing here says they are not.`)
      expect(reconnectBanner(false, waiting)?.detail).toBe(counted)
    })

    it('does not name it for a session whose own link is down while the host is in contact', () => {
      const own = reconnectBanner(false, [], { noRoom: null }, true)
      expect(own?.title).toBe('Not in contact with this host')
      expect(own?.detail).toContain(first)
      expect(own?.detail).not.toMatch(/kr doctor|on and online/)
      const full = reconnectBanner(false, waiting, { noRoom: 'this host holds as many sessions as it can' }, true)
      expect(full?.title).toBe('This host holds as many sessions as it can')
      expect(full?.detail).toContain(counted)
      expect(full?.detail).not.toMatch(/kr doctor|on and online/)
    })

    it('has nothing to name while the host is in contact', () => {
      const out = outWhileLost(new Set(), false, waiting)
      expect(reconnectBanner(true, waiting, null, true, out)?.detail).not.toMatch(/kr doctor|on and online/)
      expect(reconnectBanner(true, [], null, true)).toBeNull()
    })
  })
})

describe('drafts', () => {
  const target = { sessionId: 's1', applicationInstanceId: 'app1', agentBindingRevision: '4' }

  it('keeps the text when the connection goes away, and only drops the association', () => {
    const draft = edit(startDraft('d1', target, 0), 'half a thought', 1)
    const detached = connectionLost(draft)
    expect(detached.text).toBe('half a thought')
    expect(detached.revision).toBe(draft.revision)
    expect(detached.state).toBe('detached')
    expect(detached.attachmentId).toBeNull()
  })

  it('rebinds to an unchanged target, and conflicts on a changed binding', () => {
    const draft = connectionLost(edit(startDraft('d1', target, 0), 'text', 1))
    expect(rebind(draft, target, 'att-2').state).toBe('bound')
    expect(rebind(draft, { ...target, agentBindingRevision: '5' }, 'att-2').state).toBe('conflicted')
    expect(rebind(draft, { ...target, applicationInstanceId: 'app2' }, 'att-2').state).toBe(
      'conflicted'
    )
    expect(rebind(draft, null, 'att-2').state).toBe('orphaned')
  })

  it('offers a rebind to a detached draft only', () => {
    const bound = edit(startDraft('d1', target, 0), 'text', 1)
    const detached = connectionLost(bound)
    const conflicted = rebind(detached, { ...target, agentBindingRevision: '9' }, 'att-2')
    const orphaned = rebind(detached, null, 'att-2')
    // A draft that is not detached has no association to restore, and a conflict or an orphan is
    // for the person to settle: what the host reports now changes none of the three.
    expect(rebind(bound, { ...target, agentBindingRevision: '9' }, 'att-2')).toBe(bound)
    expect(rebind(conflicted, target, 'att-2')).toBe(conflicted)
    expect(rebind(orphaned, target, 'att-2')).toBe(orphaned)
  })

  it('binds a draft that holds nothing, or never learnt its conversation, to the one now current', () => {
    const moved = { ...target, agentBindingRevision: '9' }
    const empty = connectionLost(startDraft('d1', target, 0))
    expect(rebind(empty, moved, 'att-2')).toMatchObject({ state: 'bound', target: moved })
    const early = connectionLost(
      edit(
        startDraft('d2', { sessionId: 's1', applicationInstanceId: null, agentBindingRevision: null }, 0),
        'written before the agent was read',
        1
      )
    )
    expect(rebind(early, target, 'att-2')).toMatchObject({ state: 'bound', target })
    // Another session is still a session that has gone.
    expect(rebind(early, { ...target, sessionId: 's2' }, 'att-2').state).toBe('orphaned')
  })

  it('keeps a draft that holds only a file to the conversation it was written for', () => {
    const file = {
      localId: 'file-1',
      transferId: 'transfer-1',
      name: 'trace.log',
      byteLen: 12,
      mediaType: 'text/plain',
      presentedAsImage: false,
      upload: 'uploaded' as const,
      acceptedUpstream: false,
      handle: null
    }
    const withFile = connectionLost({ ...startDraft('d1', target, 0), attachments: [file] })
    expect(withFile.text).toBe('')
    expect(rebind(withFile, { ...target, agentBindingRevision: '9' }, 'att-2').state).toBe('conflicted')
  })

  it('never submits a conflicted draft, and clears the conflict only on an explicit retarget', () => {
    const conflicted = rebind(
      connectionLost(edit(startDraft('d1', target, 0), 'text', 1)),
      { ...target, agentBindingRevision: '9' },
      'att-2'
    )
    expect(submittable(conflicted)).toBe(false)
    expect(notSubmittableBecause(conflicted, false, true)).toMatch(/Choose whether it goes to the new one/)

    const retargeted = retarget(conflicted, { ...target, agentBindingRevision: '9' }, 'att-2')
    expect(retargeted.state).toBe('bound')
    expect(submittable(retargeted)).toBe(true)
  })

  it('keeps what was written to the conversation it was written for', () => {
    const now = { ...target, agentBindingRevision: '4' }
    // An empty draft goes with whatever conversation is current.
    const empty = againstCurrent(startDraft('d1', { ...target, applicationInstanceId: null }, 0), now)
    expect(empty.target).toEqual(now)
    expect(empty.state).toBe('bound')
    // Written, it keeps that conversation; the same conversation leaves it as it was.
    const written = edit(empty, 'text', 1)
    expect(againstCurrent(written, now)).toBe(written)
    // A conversation that moved conflicts it, and nothing sends it on.
    const moved = againstCurrent(written, { ...now, agentBindingRevision: '5' })
    expect(moved.state).toBe('conflicted')
    expect(moved.target).toEqual(now)
    expect(submittable(moved)).toBe(false)
    // Written before any conversation was known, it takes the first one.
    const early = edit(startDraft('d2', { ...target, applicationInstanceId: null }, 0), 'early', 1)
    expect(againstCurrent(early, now).target).toEqual(now)
    // With no agent known, nothing changes.
    expect(againstCurrent(written, null)).toBe(written)
  })

  it('sends no prompt that would leave a file on the draft behind', () => {
    const file = {
      localId: 'f-1',
      transferId: 't-1',
      name: 'diagram.png',
      byteLen: 10,
      mediaType: 'image/png',
      presentedAsImage: true,
      upload: 'uploaded' as const,
      acceptedUpstream: false,
      handle: null
    }
    const withFile = { ...edit(startDraft('d1', target, 0), 'look at this', 1), attachments: [file] }
    expect(submittable(withFile)).toBe(false)
    expect(notSubmittableBecause(withFile, false, true)).toMatch(/Remove them to send the text on its own/)
    expect(submittable({ ...withFile, attachments: [] })).toBe(true)
    // One the agent took into its own composer does not hold the prompt back; one still uploading,
    // or one whose upload failed, does.
    expect(submittable({ ...withFile, attachments: [{ ...file, acceptedUpstream: true }] })).toBe(
      true
    )
    for (const upload of ['uploading', 'failed'] as const) {
      expect(
        submittable({ ...withFile, attachments: [{ ...file, transferId: null, upload }] })
      ).toBe(false)
    }
  })

  it('keeps the first conversation a draft written before any was known learns', () => {
    const early = edit(startDraft('d1', { ...target, applicationInstanceId: null }, 0), 'early', 1)
    const first = { ...target, agentBindingRevision: '4' }
    const kept = adoptFirstTarget(early, first)
    expect(kept.target).toEqual(first)
    // From then on a move is a conflict, not a new conversation the text follows.
    expect(againstCurrent(kept, { ...first, agentBindingRevision: '5' }).state).toBe('conflicted')
    // A draft with a conversation already, or an empty one, is left as it is.
    expect(adoptFirstTarget(kept, { ...first, agentBindingRevision: '5' })).toBe(kept)
    const empty = startDraft('d2', { ...target, applicationInstanceId: null }, 0)
    expect(adoptFirstTarget(empty, first)).toBe(empty)
  })
})

/** An empty state: nothing known, which hides everything conditional. */
function emptyControlState(): ControlState {
  return {
    capabilities: new Map(),
    rights: null,
    bindingState: null,
    presentNodes: new Set(),
    flags: new Map()
  }
}

describe('declarative controls', () => {
  it('answers three values, so an unknown fact is not a false one', () => {
    const state = emptyControlState()
    expect(evaluate({ op: 'always' }, state)).toBe('true')
    expect(evaluate({ op: 'never' }, state)).toBe('false')
    expect(evaluate({ op: 'capability', capability: 'terminal.input', state: 'qualified_available' }, state)).toBe(
      'unknown'
    )
  })

  it('does not show a control whose condition it cannot evaluate, even under a negation', () => {
    const control = {
      id: 'c1',
      revision: '1',
      label: 'Do the thing',
      accessible_description: 'Do the thing',
      action_id: 'thing',
      visible_when: {
        op: 'not' as const,
        term: { op: 'capability' as const, capability: 'terminal.input', state: 'qualified_available' }
      }
    }
    expect(visibilityOf(control, emptyControlState()).kind).toBe('hidden')
  })

  it('shows a control whose usability is unknown, and does not enable it', () => {
    const control = {
      id: 'c1',
      revision: '1',
      label: 'Do the thing',
      accessible_description: 'Do the thing',
      action_id: 'thing',
      enabled_when: { op: 'flag' as const, flag: 'ready' }
    }
    const visibility = visibilityOf(control, emptyControlState())
    expect(visibility.kind).toBe('shown')
    if (visibility.kind === 'shown') {
      expect(visibility.enabled).toBe(false)
      expect(visibility.disabledReason).toMatch(/cannot tell/)
    }
  })

  it('uses the published operator names, so a real control evaluates', () => {
    const state = {
      ...emptyControlState(),
      bindingState: 'bound',
      presentNodes: new Set(['n-1'])
    }
    expect(evaluate({ op: 'binding', state: 'bound' }, state)).toBe('true')
    expect(evaluate({ op: 'binding', state: 'disabled' }, state)).toBe('false')
    expect(evaluate({ op: 'node_present', node_id: 'n-1' }, state)).toBe('true')
    expect(evaluate({ op: 'node_present', node_id: 'n-2' }, state)).toBe('false')
  })

  it('does not treat an unknown right as a right the client does not hold', () => {
    expect(evaluate({ op: 'grant', right: 'terminal.input' }, emptyControlState())).toBe('unknown')
    expect(
      evaluate(
        { op: 'grant', right: 'terminal.input' },
        { ...emptyControlState(), rights: new Set(['session.view']) }
      )
    ).toBe('false')
  })

  it('does not decide about a combinator the contract would have rejected', () => {
    // The shared evaluator refuses an empty combinator and one over the term limit. A client that
    // answered either would be deciding about a control on a condition nothing validated.
    expect(evaluate({ op: 'all', terms: [] }, emptyControlState())).toBe('unknown')
    expect(evaluate({ op: 'any', terms: [] }, emptyControlState())).toBe('unknown')
    const tooMany = Array.from({ length: 9 }, () => ({ op: 'always' }) as const)
    expect(evaluate({ op: 'all', terms: tooMany }, emptyControlState())).toBe('unknown')
  })

  it('bounds the predicate depth rather than recursing on a deep one', () => {
    let predicate = { op: 'always' } as Parameters<typeof evaluate>[0]
    for (let index = 0; index < 12; index += 1) predicate = { op: 'not', term: predicate }
    expect(evaluate(predicate, emptyControlState())).toBe('unknown')

    // Four levels is what the contract permits, and four levels evaluates.
    let permitted = { op: 'always' } as Parameters<typeof evaluate>[0]
    for (let index = 0; index < 3; index += 1) permitted = { op: 'not', term: permitted }
    expect(evaluate(permitted, emptyControlState())).toBe('false')
  })

  it('knows exactly which node kinds it draws', () => {
    expect(isRendered('markdown')).toBe(true)
    expect(isRendered('command_palette')).toBe(true)
    expect(isRendered('holographic_widget')).toBe(false)
  })
})

describe('the raw terminal', () => {
  const PLAIN = terminalScreen('8a7b6c50-22bb-4c3d-8e4f-000000000101', { columns: 80, rows: 8 }).lines[0]
    ?.pieces[0]?.rendition
  if (PLAIN === undefined) throw new Error('the scripted screen has a piece')

  it('replaces every control character a piece carries, by scalar, and keeps every other', () => {
    expect(drawableText('a\u{1b}[6n\u{7}\u{9b}\u{7f}\u{e9}\u{4e2d}')).toBe(
      `a${REPLACEMENT}[6n${REPLACEMENT}${REPLACEMENT}${REPLACEMENT}\u{e9}\u{4e2d}`
    )
  })

  it('places each piece at its own cells, leaving out one inside another and cutting one at the edge', () => {
    const whole = terminalScreen('8a7b6c50-22bb-4c3d-8e4f-000000000101', { columns: 80, rows: 8 })
    const at = (column: number, cells: number, text: string) => ({
      column,
      cells,
      text,
      rendition: PLAIN,
      hyperlink: null
    })
    const screen = {
      ...whole,
      window: { ...whole.window, columns: 8, rows: 2 },
      lines: [
        {
          row: '1',
          soft_wrapped: false,
          truncated: false,
          // Out of order, one inside another, one of no cells and one past the window's edge.
          pieces: [at(4, 1, '\u{1b}'), at(0, 3, 'abc'), at(2, 1, 'x'), at(3, 0, 'y'), at(6, 5, 'long')]
        },
        { row: '2', soft_wrapped: false, truncated: false, pieces: [at(0, 2, '\u{4e2d}')] }
      ],
      cursor: null
    }
    expect(
      placedPieces(screen).map(({ line, column, cells, text }) => [line, column, cells, text])
    ).toEqual([
      [0, 0, 3, 'abc'],
      [0, 4, 1, REPLACEMENT],
      [0, 6, 2, 'long'],
      [1, 0, 2, '\u{4e2d}']
    ])
  })

  it('copies the pieces a selection touches as lines laid out by their cells', () => {
    const whole = terminalScreen('8a7b6c50-22bb-4c3d-8e4f-000000000101', { columns: 80, rows: 8 })
    const pieces = placedPieces(whole)
    expect(copiedText(pieces)).toBe(
      [
        '$ cargo test -p kr-client',
        '   Compiling kr-client v0.1.0',
        '    Finished test profile in 12.4s',
        'ok    done',
        'test result: ok. 143 passed',
        '$'
      ].join('\n')
    )
    // A selection of the first and fourth lines' pieces keeps the lines between them, empty.
    expect(copiedText(pieces.filter((piece) => piece.line === 0 || piece.line === 3))).toBe(
      '$ cargo test -p kr-client\n\n\nok    done'
    )
    expect(copiedText([])).toBe('')
  })

  it('draws the cursor in its steady shape at its cell, and not when it is hidden or outside', () => {
    const whole = terminalScreen('8a7b6c50-22bb-4c3d-8e4f-000000000101', { columns: 80, rows: 8 })
    const at = (line: number, column: number, style: number, visible = true) =>
      placedCursor({ ...whole, cursor: { line, column, style, visible } })
    expect(at(5, 2, 1)).toEqual({ line: 5, column: 2, shape: 'block' })
    expect(at(5, 2, 4)?.shape).toBe('underline')
    expect(at(5, 2, 5)?.shape).toBe('bar')
    expect(at(5, 2, 1, false)).toBeNull()
    expect(at(8, 2, 1)).toBeNull()
    expect(at(0, 80, 1)).toBeNull()
  })

  it('says where the palette came from for each of the protocol sources', () => {
    expect(describeProvenance('profile_default')).toBe("the profile's default")
    expect(describeProvenance('client_preference')).toBe("the creating terminal's colours")
    expect(describeProvenance('light_preset')).toBe('the light preset')
    expect(describeProvenance('dark_preset')).toBe('the dark preset')
    expect(describeProvenance('explicit_change')).toBe('changed after the session began')
  })

  it('says where a window smaller than the session is, and says nothing of one that holds it', () => {
    const main = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
    expect(placeOf(terminalScreen(main, { columns: 120, rows: 40 }))).toBeNull()
    expect(placeOf(terminalScreen(main, { columns: 30, rows: 8 }))).toBe(
      "Showing columns 1–30 and lines 1–8 of the session's 80×8."
    )
    expect(placeOf(terminalScreen(main, { columns: 30, rows: 4 }, { column: 20, line: 3, above: 0 }))).toBe(
      "Showing columns 21–50 and lines 4–7 of the session's 80×8."
    )
  })

  it('says how far above the live screen a window in the history is, and when it is the oldest kept', () => {
    const main = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
    expect(placeOf(terminalScreen(main, { columns: 80, rows: 4 }, { column: 0, line: 0, above: 5 }))).toBe(
      'Showing the history, 5 rows above the live screen.'
    )
    expect(placeOf(terminalScreen(main, { columns: 80, rows: 4 }, { column: 0, line: 0, above: 1 }))).toBe(
      'Showing the history, 1 row above the live screen.'
    )
    expect(placeOf(terminalScreen(main, { columns: 80, rows: 4 }, { column: 0, line: 0, above: 12 }))).toBe(
      'Showing the history, 12 rows above the live screen, the oldest the session keeps.'
    )
  })

  it('draws a line on a phone as its pieces at their columns and spaces between them', () => {
    const line = terminalScreen('8a7b6c50-22bb-4c3d-8e4f-000000000101', { columns: 80, rows: 8 }).lines[3]
    if (line === undefined) throw new Error('the scripted screen has four lines')
    expect(stretchesOf(line).map((stretch) => stretch.text).join('')).toBe('ok    done')
    expect(stretchesOf(line).map((stretch) => stretch.column)).toEqual([0, 2, 3, 5, 6])
  })

  // KR-REQ-04.04: on a phone, a piece in exactly its cells, and one the phone cannot reproduce as
  // counted blank cells, with the pieces after it where they were.
  it('draws a piece on a phone in exactly its cells, and one a phone cannot measure as blank cells', () => {
    const at = (column: number, cells: number, text: string) => ({
      column,
      cells,
      text,
      rendition: PLAIN,
      hyperlink: null
    })
    const line = {
      row: '1',
      soft_wrapped: false,
      truncated: false,
      // Native code sends a phone only plain ASCII; these did not come from it.
      pieces: [at(0, 2, '\u{4e2d}'), at(2, 1, 'a\u{1b}'), at(3, 3, 'bcdef'), at(6, 3, 'g')]
    }
    expect(stretchesOf(line).map((stretch) => stretch.text)).toEqual(['  ', ' ', 'bcd', 'g  '])
    expect(stretchesOf(line).map((stretch) => stretch.column)).toEqual([0, 2, 3, 6])
    // The two drawn as blank cells are counted; the one cut and the one filled are not.
    expect(leftBlankOnPhone({ ...terminalScreen('8a7b6c50-22bb-4c3d-8e4f-000000000101', { columns: 9, rows: 1 }), lines: [line] })).toBe(2)
  })

  it('draws an underline on a phone in its own style and colour', () => {
    const palette = terminalScreen('8a7b6c50-22bb-4c3d-8e4f-000000000101', { columns: 80, rows: 8 })
      .palette
    expect(styleOf({ ...PLAIN, underline: 'single' }, palette)).toMatchObject({
      textDecorationLine: 'underline',
      textDecorationStyle: 'solid'
    })
    expect(styleOf({ ...PLAIN, underline: 'double' }, palette).textDecorationStyle).toBe('double')
    expect(styleOf({ ...PLAIN, underline: 'curly' }, palette).textDecorationStyle).toBe('wavy')
    expect(styleOf({ ...PLAIN, underline: 'dotted' }, palette).textDecorationStyle).toBe('dotted')
    expect(styleOf({ ...PLAIN, underline: 'dashed' }, palette).textDecorationStyle).toBe('dashed')
    expect(
      styleOf({ ...PLAIN, underline: 'curly', underline_colour: { indexed: 1 } }, palette)
        .textDecorationColor
    ).toBe('#a2352e')
    expect(styleOf({ ...PLAIN, underline: 'single' }, palette).textDecorationColor).toBeUndefined()
  })

  it('keeps the background of faint and invisible text on a phone', () => {
    const palette = terminalScreen('8a7b6c50-22bb-4c3d-8e4f-000000000101', { columns: 80, rows: 8 })
      .palette
    const faint = styleOf({ ...PLAIN, faint: true, background: { indexed: 196 } }, palette)
    expect(faint.opacity).toBeUndefined()
    expect(faint.color).toBe('rgba(220, 220, 218, 0.5)')
    expect(faint.backgroundColor).toBe('#ff0000')
    const invisible = styleOf(
      { ...PLAIN, invisible: true, underline: 'single', background: { indexed: 196 } },
      palette
    )
    expect(invisible.visibility).toBeUndefined()
    expect(invisible.color).toBe('transparent')
    expect(invisible.backgroundColor).toBe('#ff0000')
    // The underline stays, in the colour the text would have had, as the desktop draws it.
    expect(invisible.textDecorationColor).toBe('#dcdcda')
  })

  it('draws the underline of faint, invisible text at the faint strength on a phone', () => {
    const palette = terminalScreen('8a7b6c50-22bb-4c3d-8e4f-000000000101', { columns: 80, rows: 8 })
      .palette
    const style = styleOf({ ...PLAIN, faint: true, invisible: true, underline: 'single' }, palette)
    expect(style.color).toBe('transparent')
    expect(style.textDecorationColor).toBe('rgba(220, 220, 218, 0.5)')
  })

  it('names what a screen warns of, in the words and the order both views show', () => {
    const whole = terminalScreen('8a7b6c50-22bb-4c3d-8e4f-000000000101', { columns: 80, rows: 8 })
    expect(warningsOf({ ...whole, replaced: 0 }, 0)).toEqual([])
    // What the view's own renderer left blank is counted with what native code did.
    expect(warningsOf({ ...whole, replaced: 0 }, 1)).toEqual([
      { id: 'substituted-count', words: '1 left blank' }
    ])
    expect(
      warningsOf(
        {
          ...whole,
          degraded: true,
          replaced: 2,
          lines: whole.lines.map((line, index) => (index === 4 ? { ...line, truncated: true } : line))
        },
        1
      )
    ).toEqual([
      { id: 'substituted-count', words: '3 left blank' },
      { id: 'rows-truncated', words: 'Rows cut short' },
      { id: 'screen-degraded', words: 'Shortened by the session' }
    ])
  })

  it('swaps the colours of a reversed piece on a phone', () => {
    const palette = terminalScreen('8a7b6c50-22bb-4c3d-8e4f-000000000101', { columns: 80, rows: 8 })
      .palette
    expect(styleOf({ ...PLAIN, reverse: true }, palette)).toMatchObject({
      color: '#071217',
      backgroundColor: '#dcdcda'
    })
    expect(styleOf({ ...PLAIN, foreground: { indexed: 1 } }, palette).color).toBe('#a2352e')
    expect(styleOf({ ...PLAIN, foreground: { indexed: 196 } }, palette).color).toBe('#ff0000')
  })

  it('gives the wheel to the application in control mode unless the program reports no mouse, whatever is held', () => {
    // The program reads a mouse in a form the view writes or in one it cannot, or no screen is held:
    // the view counts the turns, at the cell under the pointer, and takes nothing of it.
    for (const program of ['reaches', 'unwritable', null] as const) {
      expect(routeWheel('control', { deltaX: 0, deltaY: 48, zoomGesture: false, sideways: false }, program)).toEqual({
        kind: 'application'
      })
      expect(routeWheel('control', { deltaX: 0, deltaY: 48, zoomGesture: true, sideways: true }, program)).toEqual({
        kind: 'application'
      })
    }
  })

  it('moves the window with the wheel in control mode while the program reports no mouse, and leaves the zoom gesture alone', () => {
    expect(routeWheel('control', { deltaX: 16, deltaY: 32, zoomGesture: false, sideways: false }, 'unreported')).toEqual({
      kind: 'pan',
      across: 16,
      down: 32
    })
    expect(routeWheel('control', { deltaX: 0, deltaY: 40, zoomGesture: false, sideways: true }, 'unreported')).toEqual({
      kind: 'pan',
      across: 40,
      down: 0
    })
    expect(routeWheel('control', { deltaX: 0, deltaY: -16, zoomGesture: true, sideways: false }, 'unreported')).toEqual({
      kind: 'application'
    })
  })

  it('moves the window with the wheel in view mode, sideways with Shift, and zooms with a zoom gesture', () => {
    for (const program of ['reaches', 'unreported', null] as const) {
      expect(routeWheel('view', { deltaX: 16, deltaY: 32, zoomGesture: false, sideways: false }, program)).toEqual({
        kind: 'pan',
        across: 16,
        down: 32
      })
    }
    expect(routeWheel('view', { deltaX: 0, deltaY: 40, zoomGesture: false, sideways: true }, null)).toEqual({
      kind: 'pan',
      across: 40,
      down: 0
    })
    expect(routeWheel('view', { deltaX: 0, deltaY: -16, zoomGesture: true, sideways: false }, null)).toEqual({
      kind: 'zoom',
      steps: 1
    })
  })

  it('says of the wheel only what is true: it reaches the program, the view cannot write it, or nothing at all', () => {
    expect(wheelWords('reaches')).toBe('The program gets the wheel.')
    // A view that holds no screen sends no turn, so it says nothing of one.
    expect(wheelWords(null)).toBeNull()
    expect(wheelWords('unwritable')).toBe(
      'The program asks for the wheel in a form this view cannot send. Look around to scroll.'
    )
    // A program that reports no mouse leaves the wheel to the window: there is no tip.
    expect(wheelWords('unreported')).toBeNull()
  })

  it('knows a window above the live screen, and a screen it has none of', () => {
    const main = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
    expect(aboveLive(null)).toBe(false)
    expect(aboveLive(terminalScreen(main, { columns: 80, rows: 4 }))).toBe(false)
    expect(aboveLive(terminalScreen(main, { columns: 80, rows: 4 }, { column: 0, line: 2, above: 0 }))).toBe(false)
    expect(aboveLive(terminalScreen(main, { columns: 80, rows: 4 }, { column: 0, line: 0, above: 1 }))).toBe(true)
  })

  it('keeps the zoom inside its own range', () => {
    expect(zoomBy(0, -5)).toBe(0)
    expect(zoomBy(ZOOM_STEPS.length - 1, 5)).toBe(ZOOM_STEPS.length - 1)
  })
})

describe('motion', () => {
  it('settles without overshooting when it is critically damped', () => {
    let state = { value: 400, velocity: 0 }
    let maximumBelowTarget = 0
    for (let step = 0; step < 240; step += 1) {
      state = stepSpring(state, 0, { damping: 1, response: 0.35 }, 1 / 60)
      maximumBelowTarget = Math.min(maximumBelowTarget, state.value)
    }
    expect(Math.abs(state.value)).toBeLessThan(0.5)
    expect(maximumBelowTarget).toBeGreaterThan(-1)
  })

  it('projects a flick further the faster it was', () => {
    expect(projectEndpoint(0, 1000)).toBeGreaterThan(projectEndpoint(0, 500))
    expect(projectEndpoint(100, 0)).toBe(100)
  })

  it('resists more the further past the boundary a drag goes', () => {
    const little = rubberband(20, 400)
    const lot = rubberband(200, 400)
    expect(little).toBeLessThan(20)
    expect(lot).toBeLessThan(200)
    expect(lot / 200).toBeLessThan(little / 20)
  })

  it('dismisses on a flick that has barely moved, and not on a slow drag that has not', () => {
    expect(shouldDismiss(30, 1500, 400)).toBe(true)
    expect(shouldDismiss(30, 0, 400)).toBe(false)
    expect(shouldDismiss(260, 0, 400)).toBe(true)
  })

  it('does not dismiss when the gesture reversed, however far it had travelled', () => {
    expect(shouldDismiss(300, -900, 400)).toBe(false)
  })
})

describe('the frame scheduler', () => {
  it('uses the animation frame when there is one', () => {
    const frame = vi.fn((callback: FrameRequestCallback) => {
      callback(0)
      return 1
    })
    vi.stubGlobal('requestAnimationFrame', frame)
    const flushed: number[][] = []
    const batcher = new FrameBatcher<number>((batch) => {
      flushed.push([...batch])
    })
    batcher.push(1)
    expect(frame).toHaveBeenCalledOnce()
    expect(flushed).toEqual([[1]])
    vi.unstubAllGlobals()
  })
})

describe('the words for a failure', () => {
  it('are the failure’s own words, and never none', () => {
    expect(failureMessage({ code: 'X', message: 'The host said no.', user_action: 'retry' })).toBe(
      'The host said no.'
    )
    expect(failureMessage(new Error('The call failed.'))).toBe('The call failed.')
    for (const wordless of [
      { code: 'X', message: '', user_action: 'retry' },
      { code: 'X', message: '   ', user_action: 'retry' },
      new Error(''),
      'not a failure shape',
      null
    ]) {
      expect(failureMessage(wordless)).toBe('That did not work. Try again.')
    }
  })
})

describe("a raw view's presentation", () => {
  const view = 'a77ac4ed-0000-4000-8000-000000000001'

  /** A view's own summary, as its attach answers it. */
  function summary(
    attachmentId: string,
    presentation: AttachmentSummary['presentation'],
    reason?: PresentationReason
  ): AttachmentSummary {
    return {
      attached_at_ms: '1',
      attachment_id: attachmentId,
      claim_geometry: false,
      dimensions: { columns: '120', rows: '40' },
      granted: ['observe_terminal'],
      mode: presentation === null ? 'semantic' : 'terminal',
      ordinal: '1',
      presentation,
      ...(reason === undefined ? {} : { presentation_reason: reason }),
      terminal_profile_id: null
    }
  }

  it('gives a viewport the reason in the host words for each of the seven reasons', () => {
    for (const [reason, words] of Object.entries(PRESENTATION_REASONS) as [PresentationReason, string][]) {
      const read = presentationOf(summary(view, 'viewport', reason))
      expect(read).toEqual({
        state: 'viewport',
        reason,
        sentence: `This view is shown a viewport because ${words}.`
      })
    }
  })

  it('says the host reported nothing for a summary with no presentation, and a direct one plainly', () => {
    expect(presentationOf(summary(view, null)).state).toBe('unreported')
    expect(presentationOf(summary(view, 'direct'))).toEqual({
      state: 'direct',
      reason: null,
      sentence: "This view is shown the session's output directly."
    })
  })

  it('never takes a viewport with no reason for a direct presentation', () => {
    const read = presentationOf(summary(view, 'viewport'))
    expect(read.state).toBe('viewport')
    expect(read.reason).toBeNull()
    expect(read.sentence).not.toContain('directly')
  })

  it('words each reason exactly as the host does', () => {
    // The protocol crate's own sentence for each reason, read from its source: the arms of
    // `PresentationReason::describe`, with each Rust line continuation joined the way Rust joins it.
    const body = attachmentSource.slice(attachmentSource.indexOf('pub const fn describe(self)'))
    const described: Record<string, string> = {}
    for (const arm of body.matchAll(/Self::(\w+) => \{?\s*"((?:[^"\\]|\\.)*)"/gs)) {
      if (Object.keys(described).length === 7) break
      const name = arm[1].replace(/[A-Z]/g, (letter: string, at: number) =>
        (at === 0 ? '' : '_') + letter.toLowerCase()
      )
      described[name] = arm[2].replace(/\\\n\s*/g, '')
    }
    expect(described).toEqual(PRESENTATION_REASONS)
  })
})

