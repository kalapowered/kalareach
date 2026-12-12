/**
 * Every kind of history entry and document node has a label in words, and a kind this application
 * does not know is called by a generic name, never by its identifier.
 *
 * KR-REQ-13.19: a screen reader reads what the screen says, and an identifier such as
 * `thread.started` is not language: it is spelled out, and a style that sets labels in capitals
 * made it worse.
 */

import { describe, expect, it } from 'vitest'

// Where the worker names the observed events it records, and the words each kind of history entry
// carries on the wire.
import bridge from '../../../crates/kr-worker/src/broker/bridge.rs?raw'
import semantic from '../../../crates/kr-worker/src/broker/semantic.rs?raw'

import { RENDERED_NODE_KINDS } from '../src/model/controls'
import {
  entryLabel,
  nodeKindLabel,
  UNKNOWN_ENTRY_LABEL,
  UNKNOWN_NODE_LABEL
} from '../src/model/entry-label'

/**
 * The arms of one function of a Rust source, one per line: the function stands in the `impl` block
 * that opens with `block`, and ends at the closing brace of its own indent.
 */
function armsOf(source: string, block: string, signature: string, what: string): string[] {
  const scope = source.indexOf(block)
  expect(scope, `the worker has \`${block}\``).toBeGreaterThanOrEqual(0)
  const start = source.indexOf(signature, scope)
  expect(start, `the worker names ${what} in \`${signature}\``).toBeGreaterThan(scope)
  const end = source.indexOf('\n    }\n', start)
  expect(end, `the function that names ${what} ends`).toBeGreaterThan(start)
  const body = source.slice(start, end)
  // Every arm answers on its own line, however it is spaced; an arm that does anything else would
  // leave a kind this test cannot read, so there is none.
  expect(body, `every arm that names ${what} answers on one line`).not.toMatch(/=>\s*\{/)
  return body.split('\n').filter((line) => line.includes('=>'))
}

// The broker also records turns directly, without an ObservedEvent.
function recordedKinds(): { all: string[]; observed: string[] } {
  const wireArms = armsOf(semantic, 'impl HistoryKind {', 'pub const fn as_str(self)', 'a kind’s words')
  const wire = [...wireArms.join('\n').matchAll(/Self::(\w+)\s*=>\s*"([^"]+)"/g)].map(
    (match) => [match[1] ?? '', match[2] ?? ''] as const
  )
  expect(wire, 'a word read for every kind the worker names').toHaveLength(wireArms.length)
  expect(wire.length, 'the worker names at least one kind in words').toBeGreaterThan(0)
  const words = new Map(wire)

  const arms = armsOf(bridge, 'impl ObservedEvent {', 'pub const fn kind(self)', 'its observed kinds')
  const named = [...arms.join('\n').matchAll(/=>\s*HistoryKind::(\w+)/g)].map(
    (match) => match[1] ?? ''
  )
  expect(named, 'a kind read for every arm').toHaveLength(arms.length)
  expect(named.length, 'the worker records at least one observed kind').toBeGreaterThan(0)
  const observed = named.map((name) => {
    const word = words.get(name)
    if (word === undefined) {
      throw new Error(`\`HistoryKind::${name}\` has no words in \`HistoryKind::as_str\``)
    }
    return word
  })
  return { all: wire.map(([, word]) => word), observed }
}

/** What a person can read as words: a capital to begin, and none of an identifier's marks in it. */
function isWords(label: string): boolean {
  return /^[A-Z]/.test(label) && !/[._]|[a-z][A-Z]/.test(label)
}

/** Each kind and what a person is told it is, written out so a change of a label is a change here. */
const ENTRY_LABELS = {
  message: 'Agent message',
  'thread.started': 'Conversation started',
  'thread.continued': 'Conversation continued',
  'thread.ended': 'Conversation ended',
  'turn.started': 'Turn started',
  'turn.ended': 'Turn ended',
  'turn.dropped': 'Turn dropped',
  'tool.finished': 'Tool finished',
  'tool.failed': 'Tool failed',
  notification: 'Notice'
} as const

const NODE_LABELS = {
  message: 'Message',
  markdown: 'Message',
  tool: 'Tool',
  diff: 'Changes',
  progress: 'Progress',
  form: 'Form',
  attachment: 'Attachment',
  attachment_entry: 'Request for a file',
  approval_ref: 'Decision',
  terminal_ref: 'Terminal',
  action_button: 'Action',
  action_group: 'Actions',
  command_palette: 'Commands'
} as const

describe('the labels of the history entries (KR-REQ-13.19)', () => {
  it('are exactly these, in words', () => {
    for (const [kind, label] of Object.entries(ENTRY_LABELS)) expect(entryLabel(kind), kind).toBe(label)
    for (const [kind, label] of Object.entries(NODE_LABELS)) expect(nodeKindLabel(kind), kind).toBe(label)
    // Nothing this application draws, or the worker records, is missing from what is written out.
    expect(Object.keys(NODE_LABELS).sort()).toEqual([...RENDERED_NODE_KINDS].sort())
    expect(Object.keys(ENTRY_LABELS).sort()).toEqual(['message', ...recordedKinds().all].sort())
  })

  it('names a conversation starting in words', () => {
    expect(entryLabel('thread.started')).toBe('Conversation started')
    expect(entryLabel('thread.continued')).toBe('Conversation continued')
    expect(entryLabel('thread.ended')).toBe('Conversation ended')
  })

  it('names tools, notices and the agent’s own messages in words', () => {
    expect(entryLabel('tool.finished')).toBe('Tool finished')
    expect(entryLabel('tool.failed')).toBe('Tool failed')
    expect(entryLabel('notification')).toBe('Notice')
    expect(entryLabel('message')).toBe('Agent message')
  })

  it('has a label in words for every kind the worker records', () => {
    const { all, observed } = recordedKinds()
    expect(observed).toEqual(
      expect.arrayContaining([
        'thread.started',
        'thread.continued',
        'thread.ended',
        'tool.finished',
        'tool.failed',
        'notification',
        'turn.ended'
      ])
    )
    // Nine kinds on the worker's list, and the message an agent writes, which is not on it.
    expect(all).toEqual(
      expect.arrayContaining([
        'thread.started',
        'thread.continued',
        'thread.ended',
        'tool.finished',
        'tool.failed',
        'notification',
        'turn.started',
        'turn.ended',
        'turn.dropped'
      ])
    )
    expect(all.length, 'a kind the worker gains is read here').toBeGreaterThanOrEqual(9)
    for (const kind of ['message', ...all]) {
      const label = entryLabel(kind)
      expect(label, `the label of ${kind}`).not.toBe(UNKNOWN_ENTRY_LABEL)
      expect(isWords(label), `the label of ${kind}: ${label}`).toBe(true)
    }
  })

  it('calls a kind it does not know by a generic label in words, never by the identifier', () => {
    for (const kind of [
      'plan.revised',
      'x.custom_event',
      'THREAD.STARTED',
      '',
      'constructor',
      '__proto__',
      'toString'
    ]) {
      const label = entryLabel(kind)
      expect(label).toBe(UNKNOWN_ENTRY_LABEL)
      expect(isWords(label)).toBe(true)
      if (kind !== '') expect(label.toLowerCase()).not.toContain(kind.toLowerCase())
    }
  })
})

describe('the labels of the document nodes (KR-REQ-13.19)', () => {
  it('has a label in words for every kind the application draws', () => {
    for (const kind of RENDERED_NODE_KINDS) {
      const label = nodeKindLabel(kind)
      expect(label, `the label of ${kind}`).not.toBe(UNKNOWN_NODE_LABEL)
      expect(isWords(label), `the label of ${kind}: ${label}`).toBe(true)
    }
  })

  it('calls a kind it does not know by a generic label in words, never by the identifier', () => {
    for (const kind of ['sparkline', 'unknown', 'a_new_kind', 'constructor', '__proto__']) {
      const label = nodeKindLabel(kind)
      expect(label).toBe(UNKNOWN_NODE_LABEL)
      expect(isWords(label)).toBe(true)
    }
  })
})
