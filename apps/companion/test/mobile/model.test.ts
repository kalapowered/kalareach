/**
 * The mobile models, held to the sentences in the specification that produced them.
 *
 * Every test here names the row it is about. The rules these models exist to keep are rules about
 * what the interface is allowed to claim, and a rule like that is only kept if something fails
 * when it is broken.
 */

import { describe, expect, it } from 'vitest'

import type { AttentionItem, AttentionReadResult, Receipt } from '@kalareach/protocol'

import { type Keyed, READ_SUPERSEDED, type ReadKey, supersededRead } from '../../src/host/port'

import { connectionLost, edit, startDraft, type Draft } from '../../src/model/drafts'
import { ReceiptReads, supersessionFor } from '../../src/model/receipt-reads'
import { queued, sent, unresolved, type Submission } from '../../src/model/receipts'
import {
  count,
  describeElapsed,
  detailOf,
  emptyMessage,
  filter,
  inboxNotes,
  isQuietItem,
  MAX_INBOX_PAGES,
  order,
  readWholeInbox
} from '../../src/model/attention'
import {
  ACCESSORY_KEYS,
  NO_LATCH,
  afterKey,
  describeLatch,
  pressModifier,
  rowKey
} from '../../src/mobile/model/accessory'
import {
  HOST_FILE_LIMIT,
  handedLimit,
  admit,
  attributesFor,
  cameraOffer,
  describeBytes
} from '../../src/mobile/model/media'
import { describeMode } from '../../src/mobile/model/gestures'
import {
  EMPTY_DURABLE_STATE,
  onResume,
  persist,
  rebindAll,
  recoveryBanner,
  restore,
  summarise
} from '../../src/mobile/model/lifecycle'
import {
  SUBMISSIONS_KEY,
  deviceStore,
  memoryStore,
  readRecord,
  writeRecord
} from '../../src/mobile/model/store'
import {
  describeAccount,
  describeOutcome,
  describeUnavailable,
  signInHelp,
  usageFraction
} from '../../src/model/account'
import { wordingText } from '../../src/model/wording'
import { detectSurface, minimumTarget, showsBackControl, TOUCH_TARGET } from '../../src/mobile/platform'

const NOW = 1_763_000_000_000

function item(over: Partial<AttentionItem> & Pick<AttentionItem, 'rule'>): AttentionItem {
  return {
    key: `${over.rule}|~0123456789abcdef0123456789abcdef`,
    source: 'semantic',
    level: 'notable',
    session_id: '8a7b6c50-22bb-4c3d-8e4f-000000000101',
    summary: 'Something',
    trusted: true,
    routing: 'owner_policy',
    occurrences: '1',
    first_seen_ms: String(NOW),
    last_seen_ms: String(NOW),
    notification: 'delivered',
    awaiting_delivery: false,
    acknowledged: false,
    uncertain: false,
    revision: '1',
    automation: null,
    ...over
  }
}

function inbox(items: AttentionItem[], over: Partial<AttentionReadResult> = {}): AttentionReadResult {
  return {
    items,
    more: false,
    dropped: '0',
    gaps: [],
    quiet_hours: null,
    quiet_now: false,
    quiet_hours_provable: true,
    ...over
  }
}

const INBOX = inbox([
  item({ rule: 'attention.review_ready', last_seen_ms: String(NOW - 1000) }),
  item({
    rule: 'attention.host_contact_lost',
    source: 'receipts',
    session_id: null,
    summary: 'studio',
    first_seen_ms: String(NOW - 2_400_000)
  }),
  item({ rule: 'attention.command_failed', source: 'host_events', last_seen_ms: String(NOW - 500) }),
  item({ rule: 'attention.pending_approval', level: 'urgent', last_seen_ms: String(NOW - 2000) })
])

const KEY: ReadKey = { host: { kind: 'local' }, epoch: 1, link: 1 }

describe('reading the whole inbox (KR-REQ-13.09)', () => {
  /** An inbox of `total` items, served `size` at a time, oldest first, as the host pages it. */
  function paged(total: number, size: number) {
    const all = Array.from({ length: total }, (_, index) =>
      item({ rule: 'attention.application_notice', key: `k-${String(index).padStart(4, '0')}` })
    )
    const asked: (string | null)[] = []
    const read = (after: string | null): Promise<Keyed<AttentionReadResult>> => {
      asked.push(after)
      const start = after === null ? 0 : all.findIndex((each) => each.key === after) + 1
      return Promise.resolve({
        key: KEY,
        value: inbox(all.slice(start, start + size), { more: start + size < total })
      })
    }
    return { read, asked }
  }

  it('follows the pages until the host has no more', async () => {
    const { read, asked } = paged(450, 200)
    const whole = (await readWholeInbox(read)).value
    expect(whole.items).toHaveLength(450)
    expect(whole.more).toBe(false)
    expect(asked).toEqual([null, 'k-0199', 'k-0399'])
  })

  it('stops at its bound and says the host holds more', async () => {
    const { read, asked } = paged(MAX_INBOX_PAGES * 10 + 5, 10)
    const whole = (await readWholeInbox(read)).value
    expect(asked).toHaveLength(MAX_INBOX_PAGES)
    expect(whole.more).toBe(true)
    expect(inboxNotes(whole)).toContain('The host holds more items than this list shows.')
  })

  it('reads again from the start, once, when an item it continued after has gone', async () => {
    let reads = 0
    const whole = await readWholeInbox((after) => {
      reads += 1
      if (after !== null && reads === 2) {
        return Promise.reject({ code: 'DRAFT_CONFLICT', message: 'gone', user_action: 'retry' })
      }
      return Promise.resolve({
        key: KEY,
        value: inbox([item({ rule: 'attention.review_ready', key: after === null ? 'a' : 'b' })], {
          more: after === null
        })
      })
    })
    expect(reads).toBe(4)
    expect(whole.value.items.map((each) => each.key)).toEqual(['a', 'b'])
    expect(whole.key).toEqual(KEY)
  })

  it('fails with READ_SUPERSEDED when a later page carries another key or is superseded', async () => {
    const moved: ReadKey = { ...KEY, epoch: 2 }
    const second = (key: ReadKey) => (after: string | null) =>
      Promise.resolve({
        key: after === null ? KEY : key,
        value: inbox([item({ rule: 'attention.review_ready', key: after === null ? 'a' : 'b' })], {
          more: after === null
        })
      })
    await expect(readWholeInbox(second(moved))).rejects.toMatchObject({ code: READ_SUPERSEDED })
    // The same key on every page is the whole inbox, under that key.
    await expect(readWholeInbox(second(KEY))).resolves.toMatchObject({ key: KEY })
    // A page that was superseded fails the whole read, and the read is not repeated.
    let reads = 0
    await expect(
      readWholeInbox((after) => {
        reads += 1
        return after === null
          ? Promise.resolve({ key: KEY, value: inbox([item({ rule: 'attention.review_ready', key: 'a' })], { more: true }) })
          : Promise.reject(supersededRead())
      })
    ).rejects.toMatchObject({ code: READ_SUPERSEDED })
    expect(reads).toBe(2)
  })
})

describe('the attention inbox (KR-REQ-13.01, 13.02)', () => {
  it('tells the four kinds apart and puts what is waiting for a person first', () => {
    const rows = order(INBOX, NOW)
    expect(rows.map((row) => row.kind)).toEqual([
      'pending_decision',
      'failed_action',
      'awaiting_review',
      'disconnected'
    ])
    expect(new Set(rows.map((row) => row.label)).size).toBe(4)
    expect(new Set(rows.map((row) => row.tone)).size).toBe(4)
  })

  it('sorts the most recent first within a kind, reading the times as counters', () => {
    const rows = order(
      inbox([
        item({ rule: 'attention.command_failed', key: 'older', last_seen_ms: '9007199254740992' }),
        item({ rule: 'attention.adapter_failed', key: 'newer', last_seen_ms: '9007199254740993' })
      ]),
      NOW
    )
    expect(rows.map((row) => row.item.key)).toEqual(['newer', 'older'])
  })

  it('never turns lost contact into a claim that anything is stuck or failed', () => {
    const lost = detailOf(
      item({ rule: 'attention.host_contact_lost', first_seen_ms: String(NOW - 40 * 60 * 1000) }),
      NOW
    )
    expect(lost).toContain('No contact for 40 minutes')
    expect(lost).toContain('may still be running')
    for (const forbidden of ['stuck', 'hung', 'failed', 'crashed', 'dead', 'stalled']) {
      expect(lost.toLowerCase()).not.toContain(forbidden)
    }
  })

  it('reports elapsed time as elapsed time', () => {
    expect(describeElapsed(1000)).toBe('1 second')
    expect(describeElapsed(90_000)).toBe('1 minute')
    expect(describeElapsed(3 * 3600_000)).toBe('3 hours')
    expect(describeElapsed(50 * 3600_000)).toBe('2 days')
  })

  it('counts a lost host apart from the things a person can act on', () => {
    const counts = count(INBOX)
    expect(counts.disconnected).toBe(1)
    expect(counts.actionable).toBe(3)
  })

  it('offers a decision on an approval or a question in a session, and none on a host it cannot reach', () => {
    const rows = order(INBOX, NOW)
    expect(rows.find((row) => row.kind === 'disconnected')?.actionable).toBe(false)
    expect(rows.find((row) => row.kind === 'pending_decision')?.actionable).toBe(true)
    const question = order(inbox([item({ rule: 'attention.pending_input' })]), NOW)[0]
    expect(question?.kind).toBe('pending_decision')
    expect(question?.actionable).toBe(true)
    const waiting = order(inbox([item({ rule: 'attention.input_idle_reminder' })]), NOW)[0]
    expect(waiting?.actionable).toBe(true)
    // An item that names no session has nowhere to be answered.
    const hostWide = order(
      inbox([item({ rule: 'attention.pending_input', session_id: null })]),
      NOW
    )[0]
    expect(hostWide?.actionable).toBe(false)
  })

  it('reads the kind aloud rather than leaving it to a colour', () => {
    for (const row of order(INBOX, NOW)) {
      expect(row.announcement.startsWith(row.label)).toBe(true)
    }
  })

  it('filters to one kind', () => {
    expect(filter(order(INBOX, NOW), 'failed_action')).toHaveLength(1)
  })

  // An empty list shows that no item says something, not that the thing is not so: an acknowledged
  // item still stands and an item the host let go may leave its condition behind.
  it.each([
    ['pending_decision', 'No item here says that something is waiting for you.'],
    ['agent_waiting', 'No item here says that an agent is waiting for you.'],
    ['failed_action', 'No item here says that something did not finish.'],
    ['awaiting_review', 'No item here says that finished work is ready to review.'],
    ['disconnected', 'No item here says that a host is out of contact.'],
    ['automation_notice', 'No item here says that a workflow raised a notice.'],
    ['notice', 'No item here says that an application asked for attention.'],
    ['all', 'No item here says that anything needs you.']
  ] as const)('says of an empty %s list what no item in it says', (chosen, words) => {
    expect(emptyMessage(chosen)).toBe(words)
  })

  it('says a notice a program printed is not a request from the host, and never a decision', () => {
    const [notice] = order(
      inbox([
        item({
          rule: 'attention.application_notice',
          source: 'host_events',
          trusted: false,
          routing: 'lease_holder',
          summary: 'Deploy now?',
          occurrences: '3'
        })
      ]),
      NOW
    )
    expect(notice?.kind).toBe('notice')
    expect(notice?.actionable).toBe(false)
    expect(notice?.detail).toContain('A program in the session printed it.')
    expect(notice?.detail).toContain('It happened 3 times.')
  })

  it('shows a workflow’s notice under its own kind, trusted, with words that are the workflow’s', () => {
    const raised = inbox([
      item({ rule: 'attention.automation_notice', source: 'host_events', summary: 'Nightly run done' })
    ])
    const [row] = order(raised, NOW)
    expect(row?.kind, 'a workflow’s notice has a kind of its own').toBe('automation_notice')
    expect(row?.label, 'it is not an application notice').toBe('Automation notice')
    expect(row?.tone).toBe('muted')
    expect(row?.title).toBe('Nightly run done')
    expect(row?.detail).toContain('The words are the workflow’s, not the host’s.')
    expect(row?.detail, 'the host observed it, so no program printed it').not.toContain(
      'A program in the session printed it.'
    )
    expect(row?.announcement.startsWith('Automation notice.'), 'the kind is read aloud').toBe(true)
    expect(row?.actionable, 'nothing is decided on this screen').toBe(false)
    expect(count(raised).automation_notice, 'it is counted by its kind').toBe(1)
    expect(count(raised).notice, 'and not as an application notice').toBe(0)
    expect(filter(order(raised, NOW), 'automation_notice')).toHaveLength(1)
    expect(filter(order(INBOX, NOW), 'automation_notice')).toHaveLength(0)
    const [withheld] = order(inbox([item({ rule: 'attention.automation_notice', summary: null })]), NOW)
    expect(withheld?.title).toBe('An automation raised a notice')
  })

  it('shows an agent that waits under a kind of its own, in the host’s words or the rule’s', () => {
    const raised = inbox([
      item({ rule: 'attention.agent_waiting', source: 'host_events', summary: 'Claude Code needs you' })
    ])
    const [row] = order(raised, NOW)
    expect(row?.kind, 'an agent that waits has a kind of its own').toBe('agent_waiting')
    expect(row?.label).toBe('Needs you')
    expect(row?.tone).toBe('warning')
    expect(row?.title, 'the host’s own words are the title').toBe('Claude Code needs you')
    expect(row?.actionable, 'nothing on the phone answers it').toBe(false)
    expect(count(raised).agent_waiting, 'it is counted by its kind').toBe(1)
    expect(count(raised).pending_decision, 'and not as a decision').toBe(0)
    expect(count(raised).actionable, 'it needs the person, so the tab counts it').toBe(1)
    const [withheld] = order(inbox([item({ rule: 'attention.agent_waiting', summary: null })]), NOW)
    expect(withheld?.title).toBe('An agent is waiting for you')
    // It follows what is decided on the phone and comes before a failure.
    const mixed = order(
      inbox([
        item({ rule: 'attention.command_failed', source: 'host_events', key: 'failed' }),
        item({ rule: 'attention.agent_waiting', source: 'host_events', key: 'agent' }),
        item({ rule: 'attention.pending_approval', key: 'approval' })
      ]),
      NOW
    )
    expect(mixed.map((each) => each.kind)).toEqual(['pending_decision', 'agent_waiting', 'failed_action'])
  })

  it('names the rule when the host withheld the item’s own text, and says it withheld it', () => {
    const [withheld] = order(inbox([item({ rule: 'attention.pending_input', summary: null })]), NOW)
    expect(withheld?.title).toBe('A question is waiting for an answer')
    expect(withheld?.detail).toContain('did not share this item’s text')
  })

  it('lists a quiet link item as waiting, in the words of what it is, and never counts it as a decision', () => {
    const quiet = item({ rule: 'attention.quiet_item', summary: null, session_id: 'session-1' })
    const raised = inbox([quiet])
    const [row] = order(raised, NOW)
    expect(row?.title, 'the title says what is waiting and names no program').toBe('A link is waiting')
    expect(row?.detail, 'the phone draws the item from its own facts').toBe(
      'A program in this session asks to open a link on this phone.'
    )
    expect(row?.detail).not.toContain('did not share')
    expect(row?.actionable, 'nothing is answered from the list').toBe(false)
    expect(isQuietItem(quiet), 'it is a quiet item with a session').toBe(true)
    expect(count(raised).actionable, 'the tab’s count holds decisions and agents, not a link').toBe(0)
    const sessionless = item({ rule: 'attention.quiet_item', summary: null, session_id: null })
    expect(isQuietItem(sessionless), 'with no session there is nowhere to ask').toBe(false)
    expect(isQuietItem(item({ rule: 'attention.application_notice' })), 'a notice is not an item').toBe(false)
  })

  it('shows an item whose upstream result is unknown as a result nobody knows, and never as a failure', () => {
    const unknown = inbox([item({ rule: 'attention.receipt_uncertain', summary: null })])
    const [row] = order(unknown, NOW)
    expect(row?.kind, 'an uncertain receipt has a kind of its own').toBe('unknown_result')
    expect(row?.label, 'its label claims no outcome').toBe('Result unknown')
    expect(row?.tone, 'and it asks to be looked at').toBe('warning')
    expect(row?.title).toBe('An action’s result is unknown')
    expect(row?.announcement.startsWith('Result unknown.'), 'the kind is read aloud').toBe(true)
    expect(row?.actionable, 'a decision is not taken on this screen').toBe(false)
    expect(count(unknown).unknown_result, 'it is counted by its kind').toBe(1)
    expect(filter(order(unknown, NOW), 'unknown_result')).toHaveLength(1)
    expect(filter(order(INBOX, NOW), 'unknown_result')).toHaveLength(0)
    expect(emptyMessage('unknown_result')).toBe('No item here says that an action’s result is unknown.')
  })

  it('shows an item for action results that cannot be read as results nobody read, and never as a failure', () => {
    const gap = inbox([item({ rule: 'attention.receipts_gap', summary: null })])
    const [row] = order(gap, NOW)
    expect(row?.kind, 'a gap in the results read has a kind of its own').toBe('results_not_read')
    expect(row?.label, 'its label claims no outcome').toBe('Results not read')
    expect(row?.tone, 'and it asks to be looked at').toBe('warning')
    expect(row?.title).toBe('Some action results cannot be read')
    expect(row?.announcement.startsWith('Results not read.'), 'the kind is read aloud').toBe(true)
    expect(row?.actionable, 'a decision is not taken on this screen').toBe(false)
    expect(count(gap).results_not_read, 'it is counted by its kind').toBe(1)
    expect(filter(order(gap, NOW), 'results_not_read')).toHaveLength(1)
    expect(filter(order(INBOX, NOW), 'results_not_read')).toHaveLength(0)
    expect(emptyMessage('results_not_read')).toBe('No item here says that action results cannot be read.')
  })

  it('says what the inbox let go, what it can no longer read, and why it is not holding sounds', () => {
    expect(inboxNotes(INBOX)).toEqual([])
    const notes = inboxNotes(
      inbox([], {
        dropped: '2',
        gaps: [{ source: 'questions', session_id: null, from_sequence: '4', to_sequence: null }],
        quiet_hours: { start_minute: '1320', end_minute: '420', zone: null },
        quiet_hours_provable: false
      })
    )
    expect(notes).toHaveLength(3)
    expect(notes[0]).toContain('let 2 older items go')
    expect(notes[2]).toContain('cannot prove what its clock reads')
  })
})

describe('the accessory row (KR-REQ-13.17)', () => {
  const key = (id: string) => {
    const found = ACCESSORY_KEYS.find((each) => each.id === id)
    if (!found) throw new Error(`no key ${id}`)
    return found
  }
  const NO_LOCKS = { capsLock: false, numLock: false }

  it('names each key as a keyboard names it, never as the bytes a terminal reads', () => {
    expect(ACCESSORY_KEYS.map((each) => each.key ?? each.modifier)).toEqual([
      'Escape',
      'Tab',
      'ctrl',
      'alt',
      'ArrowUp',
      'ArrowDown',
      'ArrowLeft',
      'ArrowRight',
      'Home',
      'End',
      '|',
      '-',
      '/',
      '~'
    ])
    expect(rowKey(key('esc'), NO_LATCH, NO_LOCKS)).toEqual({
      key: 'Escape',
      base: null,
      keypad: null,
      shift: false,
      alt: false,
      control: false,
      caps_lock: false,
      num_lock: false
    })
    // A character of the row is the key that makes it with nothing held.
    expect(rowKey(key('pipe'), NO_LATCH, NO_LOCKS)).toMatchObject({ key: '|', base: '|' })
  })

  it('sends a key with the modifiers the row holds for it and the locks that are on', () => {
    const control = pressModifier(NO_LATCH, 'ctrl')
    expect(rowKey(key('tab'), control, NO_LOCKS)).toMatchObject({ key: 'Tab', control: true, alt: false })
    expect(rowKey(key('up'), pressModifier(control, 'alt'), { capsLock: true, numLock: true })).toMatchObject({
      key: 'ArrowUp',
      control: true,
      alt: true,
      caps_lock: true,
      num_lock: true
    })
    // A modifier latches rather than sends.
    expect(rowKey(key('ctrl'), NO_LATCH, NO_LOCKS)).toBeNull()
  })

  it('latches a modifier for one key, then locks it, then lets it go', () => {
    const once = pressModifier(NO_LATCH, 'ctrl')
    expect(once.ctrl).toBe('once')
    expect(afterKey(once).ctrl).toBe('off')
    const locked = pressModifier(once, 'ctrl')
    expect(locked.ctrl).toBe('locked')
    expect(afterKey(locked).ctrl).toBe('locked')
    expect(pressModifier(locked, 'ctrl').ctrl).toBe('off')
  })

  it('says which of the three states a modifier is in', () => {
    expect(describeLatch(key('ctrl'), NO_LATCH)).toBe('Control, off')
    expect(describeLatch(key('ctrl'), pressModifier(NO_LATCH, 'ctrl'))).toContain('next key')
  })
})

describe('camera, library and file input (KR-REQ-13.17)', () => {
  it('opens the platform pickers through the file input', () => {
    expect(attributesFor('camera')).toEqual({ accept: 'image/*', capture: 'environment', multiple: false })
    expect(attributesFor('library').accept).toContain('image/*')
    expect(attributesFor('files').accept).toBe('*/*')
  })

  it('admits a picked file up to the hand-over bound of its surface, whatever its size within it', () => {
    for (const surface of ['ios', 'android'] as const) {
      for (const byteLen of [0, 1, 22 * 1024 * 1024, handedLimit(surface)]) {
        const admitted = admit({ name: 'photo.jpg', mediaType: 'image/jpeg', byteLen, source: 'camera' }, surface)
        expect(admitted, `${surface}, ${byteLen} bytes`).toEqual({ admitted: true })
      }
    }
  })

  it('states the bounds: 64 MiB for an iPhone, less for an Android phone, 2 GiB for the host', () => {
    expect(handedLimit('ios')).toBe(64 * 1024 * 1024)
    expect(handedLimit('desktop')).toBe(64 * 1024 * 1024)
    expect(handedLimit('android')).toBeLessThan(64 * 1024 * 1024)
    expect(HOST_FILE_LIMIT).toBe(2 * 1024 * 1024 * 1024)
  })

  it.each(['ios', 'android'] as const)('refuses a larger file by its name, its size and the bound of %s, with what to do', (surface) => {
    const limit = describeBytes(handedLimit(surface)).replace('.0 ', ' ')
    for (const byteLen of [handedLimit(surface) + 1, 22 * 1024 * 1024 * 10, HOST_FILE_LIMIT + 1]) {
      const admission = admit({ name: 'clip.mov', mediaType: 'video/quicktime', byteLen, source: 'library' }, surface)
      expect(admission.admitted, `${byteLen} bytes`).toBe(false)
      if (admission.admitted) return
      expect(admission.reason).toContain('clip.mov')
      expect(admission.reason).toContain(`at most ${limit}`)
      expect(admission.reason).toContain('Choose a smaller file.')
      // The host's own limit is no help to a person who holds the file on a phone.
      expect(admission.reason).not.toMatch(/host/)
    }
  })

  it('says a file one byte over the bound is larger than it, whatever the size rounds to', () => {
    const over = handedLimit('android') + 1
    const admission = admit({ name: 'a.mov', mediaType: 'video/quicktime', byteLen: over, source: 'files' }, 'android')
    expect(admission.admitted).toBe(false)
    if (admission.admitted) return
    const shown = /is ([0-9.]+) MB/.exec(admission.reason)?.[1]
    const limit = /at most ([0-9]+) MB/.exec(admission.reason)?.[1]
    expect(Number(shown)).toBeGreaterThan(Number(limit))
  })

  it('describes a size the way a person reads one', () => {
    expect(describeBytes(0)).toBe('0 bytes')
    expect(describeBytes(1)).toBe('1 byte')
    expect(describeBytes(2)).toBe('2 bytes')
    expect(describeBytes(512)).toBe('512 bytes')
    expect(describeBytes(2048)).toBe('2 KB')
    expect(describeBytes(3 * 1024 * 1024)).toBe('3.0 MB')
    expect(describeBytes(2 * 1024 * 1024 * 1024)).toBe('2.0 GB')
  })
})

describe('what the picker offers and says about the camera (KR-REQ-13.17)', () => {
  it('offers the camera until the system refuses it for good, and says so whenever it is refused', () => {
    // [what the system said, whether the camera closed with no picture] -> [offered, told]
    const cases: [Parameters<typeof cameraOffer>, boolean, boolean][] = [
      // Not read yet: the camera is offered and the system asks when it is pressed.
      [[null, false], true, false],
      [[null, true], true, false],
      [['granted', false], true, false],
      [['prompt', false], true, false],
      // Refused for good: pressing it would do nothing, so it is not offered, and the person is told.
      [['denied', false], false, true],
      [['denied', true], false, true],
      // The camera closed with no picture and the system would not let it open: a refusal just now.
      [['prompt', true], true, true],
      // The camera closed with no picture and it is allowed: the person cancelled it. Nothing to say.
      [['granted', true], true, false]
    ]
    for (const [input, offered, told] of cases) {
      const offer = cameraOffer(...input)
      expect({ input, offered: offer.offered, told: offer.notice !== null }).toEqual({
        input,
        offered,
        told
      })
    }
  })
})

describe('the raw terminal on a touch screen (KR-REQ-13.18, 13.17)', () => {
  it('says what each state of control does, and why control ended when it did', () => {
    const watching = { number: 0, state: 'watching', ended: null } as const
    const taking = { number: 1, state: 'taking', ended: null } as const
    const controlling = { number: 1, state: 'controlling', ended: null } as const
    expect(describeMode(watching, 'reaches')).toBe(
      'View: drag to move around the session, pinch to make the text larger or smaller.'
    )
    expect(describeMode(taking, 'reaches')).toBe('Asking the session for control…')
    expect(describeMode(controlling, 'reaches')).toBe(
      'Control: your keys and drags go to the program in this terminal.'
    )
    // A program that reports no mouse leaves the drag to the window: the tip that sent the person
    // to turn control off is gone.
    expect(describeMode(controlling, 'unreported')).toBe('Control: your keys go to the program in this terminal.')
    expect(describeMode(controlling, 'unwritable')).toBe(
      'Control: your keys go to the program, which asks for the wheel in a form this view cannot send. Turn control off to scroll.'
    )
    expect(describeMode(controlling, null)).toBe('Control: your keys go to the program in this terminal.')
    const lost = 'Control ended: another view took it, or the program changed how it reads keys.'
    expect(describeMode({ number: 1, state: 'watching', ended: lost }, 'reaches')).toBe(lost)
  })
})

describe('the durable store (KR-ACC-012)', () => {
  it('keeps a record across a restart', () => {
    const store = memoryStore()
    expect(writeRecord(store, SUBMISSIONS_KEY, [{ draftId: 'd-1' }])).toBe(true)
    expect(readRecord<{ draftId: string }[]>(store, SUBMISSIONS_KEY)).toEqual({
      kind: 'read',
      value: [{ draftId: 'd-1' }]
    })
  })

  it('leaves a record it does not understand where it is, and never replaces it', () => {
    const store = memoryStore()
    store.write(SUBMISSIONS_KEY, JSON.stringify({ version: 99, value: ['keep me'] }))
    expect(readRecord(store, SUBMISSIONS_KEY)).toEqual({ kind: 'unsupported', version: 99 })
    expect(writeRecord(store, SUBMISSIONS_KEY, [])).toBe(false)
    expect(store.read(SUBMISSIONS_KEY)).toContain('keep me')
  })

  it('tells an unreadable record from an absent one', () => {
    const store = memoryStore()
    store.write(SUBMISSIONS_KEY, 'not json at all')
    expect(readRecord(store, SUBMISSIONS_KEY)).toEqual({ kind: 'invalid' })
  })

  it('still runs when the device will not store anything', () => {
    const store = deviceStore(refusingStorage())
    expect(writeRecord(store, SUBMISSIONS_KEY, ['a'])).toBe(true)
    expect(readRecord<string[]>(store, SUBMISSIONS_KEY)).toEqual({ kind: 'read', value: ['a'] })
    expect(store.isDurable(SUBMISSIONS_KEY)).toBe(false)
  })

  it('never answers with what the device held before a write it refused', () => {
    // The device keeps the older value: reading it back would show the person a draft older than
    // the one they typed, which is worse than saying the run has no durability.
    const values = new Map<string, string>([[SUBMISSIONS_KEY, JSON.stringify({ version: 1, value: ['old'] })]])
    const failing = {
      getItem: (key: string) => values.get(key) ?? null,
      setItem: (key: string, value: string) => {
        if (key === SUBMISSIONS_KEY) throw new Error('quota')
        values.set(key, value)
      },
      removeItem: (key: string) => {
        values.delete(key)
      },
      key: () => null,
      clear: () => undefined,
      length: 0
    } as unknown as Storage
    const store = deviceStore(failing)
    expect(writeRecord(store, SUBMISSIONS_KEY, ['new'])).toBe(true)
    expect(readRecord<string[]>(store, SUBMISSIONS_KEY)).toEqual({ kind: 'read', value: ['new'] })
    expect(store.isDurable(SUBMISSIONS_KEY)).toBe(false)
  })
})

/** A device that refuses every write, which is a private window or a full disk. */
function refusingStorage(): Storage {
  return {
    getItem: () => {
      throw new Error('denied')
    },
    setItem: () => {
      throw new Error('denied')
    },
    removeItem: () => {
      throw new Error('denied')
    },
    key: () => null,
    clear: () => undefined,
    length: 0
  }
}

describe('recovery after suspension, termination and a network change (KR-ACC-012, KR-REQ-13.02)', () => {
  const target = { sessionId: 's-1', applicationInstanceId: 'app-1', agentBindingRevision: '4' }
  const draft: Draft = edit(startDraft('d-1', target, NOW), 'half a sentence', NOW)
  const submission: Submission = sent(queued('local-1', 'run it', NOW), 'action-1')

  it('keeps the draft and drops only the association when contact goes', () => {
    const after = connectionLost(draft)
    expect(after.text).toBe('half a sentence')
    expect(after.revision).toBe(draft.revision)
    expect(after.state).toBe('detached')
    expect(after.attachmentId).toBeNull()
  })

  it('reads back a cold start with no outcome claimed', () => {
    // The drafts are kept by native code and read back by the window's book; what the WebView keeps
    // is the submissions whose outcome nobody knew.
    const store = memoryStore()
    persist(store, { submissions: [submission] })
    const restored = restore(store)
    expect(restored.submissions[0]?.state).toBe('unknown')
  })

  it('puts a prompt kept from an earlier run below the action a refusal of this run names', () => {
    // The earlier run's clock had stepped back, so its prompt carries a time ahead of this run's.
    const OLDER = 'c2000000-0000-4000-8000-000000000001'
    const NAMED = 'c2000000-0000-4000-8000-000000000002'
    const sentTo = { applicationInstanceId: 'app-1', agentBindingRevision: '4' }
    const unknown = (action: string, madeAtMs: number): Submission => ({
      ...sent(queued(`local-${action}`, 'run it', madeAtMs), action),
      state: 'unknown',
      sentTo
    })
    const record = (action: string): Receipt => ({
      action_id: action,
      actor_id: 'owner:local',
      error: null,
      method: 'agent.prompt.submit',
      method_version: 1,
      payload_digest: '0'.repeat(64),
      reason: null,
      revision: '2',
      state: 'unknown',
      updated_at_ms: '100',
      accepted_deadline_ms: null
    })
    const store = memoryStore()
    persist(store, {
      submissions: [unknown(OLDER, Date.now() + 3_600_000), unknown(NAMED, NOW)]
    })
    const kept = restore(store).submissions
    const reads = new ReceiptReads()
    reads.note(record(OLDER))
    reads.note(record(NAMED))
    reads.noteRefusal(`the uncertain outcome of this subject is action ${NAMED}, not ${OLDER}`)
    expect(supersessionFor(kept, reads, sentTo)?.action_id).toBe(NAMED)
  })

  it('treats a suspension and a network change as a lost connection, not a restart', () => {
    const store = memoryStore()
    const current = { submissions: [submission], outAtBreak: [] }
    for (const resumption of ['suspended', 'network_changed'] as const) {
      const after = onResume(resumption, current, store)
      expect(after.submissions[0]?.state).toBe('sent')
    }
  })

  it('rebinds only the same target, conflicts a changed one and orphans a lost session', () => {
    const detached = connectionLost(draft)
    expect(rebindAll([detached], [{ draftId: 'd-1', target, attachmentId: 'at-9' }])[0]).toMatchObject({
      state: 'bound',
      attachmentId: 'at-9'
    })
    expect(
      rebindAll([detached], [
        { draftId: 'd-1', target: { ...target, agentBindingRevision: '5' }, attachmentId: 'at-9' }
      ])[0]
    ).toMatchObject({ state: 'conflicted', attachmentId: null })
    expect(rebindAll([detached], [{ draftId: 'd-1', target: null, attachmentId: 'at-9' }])[0]).toMatchObject({
      state: 'orphaned'
    })
  })

  it('leaves a conflicted or an orphaned draft for the person, whatever the host reports', () => {
    const conflicted = rebindAll(
      [connectionLost(draft)],
      [{ draftId: 'd-1', target: { ...target, agentBindingRevision: '5' }, attachmentId: 'at-9' }]
    )
    const orphaned = rebindAll([connectionLost(draft)], [{ draftId: 'd-1', target: null, attachmentId: 'at-9' }])
    const again = rebindAll([...conflicted, ...orphaned], [
      { draftId: 'd-1', target, attachmentId: 'at-10' }
    ])
    expect(again[0]).toBe(conflicted[0])
    expect(again[1]).toBe(orphaned[0])
  })

  it('never submits anything on the way back', () => {
    const detached = connectionLost(draft)
    const rebound = rebindAll([detached], [{ draftId: 'd-1', target, attachmentId: 'at-9' }])
    expect(rebound[0]?.text).toBe(detached.text)
    expect(unresolved([submission])).toHaveLength(1)
  })

  it('reports what recovered without reporting an action as done', () => {
    const store = memoryStore()
    persist(store, { submissions: [submission] })
    const restored = restore(store)
    const summary = summarise(restored, [connectionLost(draft)])
    expect(summary.kept).toBe(1)
    expect(summary.unresolvedActions).toBe(1)
    const banner = recoveryBanner('restarted', summary)
    expect(banner?.title).toBe('Started again')
    expect(banner?.detail).toContain('no confirmed outcome')
    expect(banner?.detail).toContain('Nothing was sent again.')
    for (const forbidden of ['applied', 'succeeded', 'sent successfully', 'completed']) {
      expect(banner?.detail.toLowerCase()).not.toContain(forbidden)
    }
  })

  it('says nothing when there is nothing to recover', () => {
    expect(recoveryBanner('cold_start', summarise(EMPTY_DURABLE_STATE, []))).toBeNull()
    // A draft written in this run is a draft, not a consequence of a break.
    expect(recoveryBanner('cold_start', summarise({ submissions: [], outAtBreak: [] }, [draft]))).toBeNull()
  })

  describe('what the recovery banner counts as an action with no confirmed outcome', () => {
    const onItsWay = [sent(queued('s2', 'next', 1), 'a2')]

    it('counts nothing for a send on its way over a live connection, whatever the run began as', () => {
      const state = { submissions: onItsWay, outAtBreak: [] }
      expect(summarise(state, []).unresolvedActions).toBe(0)
      for (const resumption of ['cold_start', 'restarted'] as const) {
        expect(recoveryBanner(resumption, summarise(state, []))).toBeNull()
      }
    })

    it('says it once, with the count, for the action an earlier run left out', () => {
      const store = memoryStore()
      persist(store, { submissions: [submission] })
      const restored = restore(store)
      const banner = recoveryBanner('cold_start', summarise(restored, []))
      expect(banner?.title).toBe('Started')
      expect(banner?.detail).toBe('1 action with no confirmed outcome. Nothing was sent again.')
      // A send made after the start is on its way, and is not added to the count.
      const later = { ...restored, submissions: [...restored.submissions, ...onItsWay] }
      expect(summarise(later, []).unresolvedActions).toBe(1)
    })

    it('counts the action that was out when the run was suspended or its network changed, and no later one', () => {
      const store = memoryStore()
      for (const resumption of ['suspended', 'network_changed'] as const) {
        const stopped = onResume(resumption, { submissions: [submission], outAtBreak: [] }, store)
        expect(stopped.outAtBreak).toEqual([submission.localId])
        const banner = recoveryBanner(resumption, summarise(stopped, []))
        expect(banner?.detail).toBe('1 action with no confirmed outcome. Nothing was sent again.')
        const later = { ...stopped, submissions: [...stopped.submissions, ...onItsWay] }
        expect(summarise(later, []).unresolvedActions).toBe(1)
        // A second stop with nothing new out keeps the same state, and adds only what is out then.
        expect(onResume(resumption, stopped, store)).toBe(stopped)
        expect(onResume(resumption, later, store).outAtBreak).toEqual([submission.localId, 's2'])
      }
    })
  })
})

describe('the commercial surface on a mobile build (KR-REQ-17.32)', () => {
  it('says plainly that no account is needed for local work', () => {
    const text = wordingText(describeAccount({ state: 'signed_out', outcome: null }, 'phone'))
    expect(text).toContain('work the same without one')
    expect(wordingText(describeAccount({ state: 'signed_in', email: 'sam@example.com' } as never, 'phone'))).toBe(
      'Signed in as sam@example.com.'
    )
  })

  it('says phone and computer on the phone, and keeps the desktop panel its own words', () => {
    const signedOut = { state: 'signed_out', outcome: null } as const
    expect(wordingText(describeAccount(signedOut, 'phone'))).toBe(
      'No account on this phone. Your computers, sessions and agents work the same without one.'
    )
    expect(wordingText(describeAccount(signedOut, 'computer'))).toBe(
      'No account on this device. Your hosts, sessions and agents work exactly as they do with one.'
    )
    expect(describeOutcome('refused', 'phone')).toBe('Sign-in did not work. Try again.')
    expect(describeOutcome('refused', 'computer')).toBe('reach.kala.to did not sign this device in.')
    expect(describeOutcome('signed_out', 'phone')).toBe('Signed out on this phone.')
    expect(describeOutcome('signed_out', 'computer')).toBe('Signed out on this device.')
    expect(describeOutcome('signed_out_pending', 'phone')).toBe(
      'Signed out on this phone. KalaReach will finish signing you out when it can reach its service.'
    )
    expect(signInHelp('phone')).toBe('Opens your browser, where you sign in with a passkey or an email code.')
    expect(signInHelp('computer')).toBe('Opens reach.kala.to, where you use a passkey or an email code.')
  })

  it('names no web address and no host on the phone in any sentence of the account', () => {
    const outcomes = [
      'cancelled',
      'refused',
      'unreachable',
      'could_not_return',
      'not_for_this_sign_in',
      'timed_out',
      'not_kept',
      'service_refused',
      'browser_failed',
      'signed_out',
      'signed_out_pending',
      'sign_out_failed'
    ] as const
    const views = [
      { state: 'signed_out', outcome: null },
      { state: 'browser_open' },
      { state: 'finishing' },
      { state: 'signed_in', email: null },
      { state: 'ended' }
    ] as const
    const said = [
      ...outcomes.map((outcome) => describeOutcome(outcome, 'phone')),
      ...views.map((view) => wordingText(describeAccount(view as never, 'phone'))),
      describeUnavailable('no_returning_browser', 'phone'),
      describeUnavailable('link_handling_off', 'phone'),
      signInHelp('phone')
    ]
    for (const sentence of said) {
      expect(sentence).not.toMatch(/reach\.kala\.to|\bhosts?\b/)
    }
  })

  it('reads a usage line as a fraction of what is included', () => {
    expect(usageFraction({ label: 'Sessions', used: 5, included: 20, unit: 'sessions' })).toBe(0.25)
    expect(usageFraction({ label: 'Sessions', used: 5, included: null, unit: 'sessions' })).toBeNull()
  })
})

describe('the platform (KR-REQ-13.19)', () => {
  it('reads each platform from what its WebView says it is', () => {
    expect(detectSurface('Mozilla/5.0 (iPhone; CPU iPhone OS 26_5 like Mac OS X)')).toBe('ios')
    expect(detectSurface('Mozilla/5.0 (Linux; Android 16; Pixel 9)')).toBe('android')
    expect(detectSurface('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', 5)).toBe('ios')
    expect(detectSurface('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', 0)).toBe('desktop')
  })

  it('uses the platform own minimum target', () => {
    expect(TOUCH_TARGET.ios).toBe(44)
    expect(TOUCH_TARGET.android).toBe(48)
    expect(minimumTarget('ios')).toBe(44)
    expect(minimumTarget('android')).toBe(48)
  })

  it('leaves going back to Android, which has its own', () => {
    expect(showsBackControl('android')).toBe(false)
    expect(showsBackControl('ios')).toBe(true)
  })
})
