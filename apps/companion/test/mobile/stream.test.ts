/**
 * The conversation's rows, the window that is drawn, the phases of a send, and the place a reader keeps.
 */

import type { AgentSnapshotEntry } from '@kalareach/protocol'
import { describe, expect, it } from 'vitest'

import { agentEntry } from '../../src/model/agent'
import type { ConversationItem } from '../../src/model/conversation'
import type { InputState } from '../../src/model/receipts'
import {
  FIRST_VIEW,
  MOST_PAGES,
  PAGE,
  anchorOf,
  atEnd,
  atLogEnd,
  buildStream,
  earlierOf,
  freshOf,
  hostRowOf,
  lastReplyOf,
  lastRowOf,
  phaseOf,
  phaseWords,
  pin,
  readsAsDone,
  rowsBehind,
  scrollFor,
  showEarlier,
  startOf,
  unpin,
  type OwnSend,
  type Phase,
  type Placed,
  type Row,
  type View
} from '../../src/mobile/model/stream'

function entry(node: number, kind = 'message', text = `row ${String(node)}`, omitted = 0): ConversationItem {
  const body: AgentSnapshotEntry = {
    binding_revision: '1',
    kind,
    node: String(node),
    observed_at: '0',
    omitted_text_bytes: String(omitted),
    text,
    turn_id: null
  }
  return { source: 'entry', ...agentEntry('instance', body) }
}

function log(count: number): ConversationItem[] {
  return Array.from({ length: count }, (_, index) => entry(index))
}

function send(
  localId: string,
  state: InputState,
  options: { text?: string; after?: string | null; files?: boolean; queued?: boolean; shown?: false; restored?: boolean } = {}
): OwnSend {
  const text = options.text ?? `text of ${localId}`
  // A send that an earlier run left has the time 0, the mark of the restore; every other send has a time.
  const base: OwnSend = { localId, text, state, error: null, createdAtMs: options.restored === true ? 0 : 1 }
  if (options.shown === false) return base
  return { ...base, shown: { after: options.after ?? null, files: options.files === true, queued: options.queued === true } }
}

function idsOf(rows: readonly Row[]): string[] {
  return rows.map((row) => row.id)
}

describe('the host’s entries as rows', () => {
  it('makes each kind its own row, by the kind and never by the words', () => {
    expect(hostRowOf(entry(1, 'message'))?.kind).toBe('message')
    expect(hostRowOf(entry(2, 'turn.ended', 'You said you were done'))?.kind).toBe('done')
    expect(hostRowOf(entry(3, 'tool.finished'))).toMatchObject({ kind: 'tool', failed: false })
    expect(hostRowOf(entry(4, 'tool.failed'))).toMatchObject({ kind: 'tool', failed: true })
    for (const kind of ['thread.started', 'thread.continued', 'thread.ended', 'notification', 'plan.revised']) {
      expect(hostRowOf(entry(5, kind))?.kind).toBe('quiet')
    }
  })

  it('labels a kind it does not know with a neutral word, never with the kind’s identifier', () => {
    const row = hostRowOf(entry(6, 'plan.revised'))
    expect(row).toMatchObject({ kind: 'quiet', label: 'Update' })
    expect(JSON.stringify(row)).not.toContain('Update from the agent')
  })

  it('carries the bytes that the host did not carry, and none where it carried all', () => {
    expect(hostRowOf(entry(7, 'message', 'cut', 1200))?.omitted).toBe(1200)
    expect(hostRowOf(entry(8, 'message', 'whole'))?.omitted).toBe(0)
  })

  it('draws no row for a document node: this layer draws entries', () => {
    const node = { source: 'node', id: 'n', revision: '1', node: { id: 'n', revision: '1' }, under: null } as unknown as ConversationItem
    expect(hostRowOf(node)).toBeNull()
  })

  it('draws no row for the host’s mark that a turn started', () => {
    expect(hostRowOf(entry(9, 'turn.started', 'The turn began'))).toBeNull()
  })

  it('draws no row for the host’s mark that a turn was dropped', () => {
    expect(hostRowOf(entry(10, 'turn.dropped', 'The turn was dropped'))).toBeNull()
  })

  it('finds the agent’s newest message, and none where the log holds no message', () => {
    const items = [entry(1), entry(2, 'tool.finished'), entry(3), entry(4, 'turn.ended'), entry(5, 'notification')]
    expect(lastReplyOf(items)).toBe(items[2]?.id)
    expect(lastReplyOf([entry(6, 'turn.ended'), entry(7, 'turn.started')])).toBeNull()
    expect(lastReplyOf([])).toBeNull()
  })

  it('counts a turn’s marks toward no row, no window figure and no place a send follows', () => {
    const items = [entry(1), entry(2, 'turn.started'), entry(3), entry(4, 'turn.dropped')]
    const stream = buildStream(items, [], FIRST_VIEW, null)
    expect(stream.ids).toEqual([items[0]?.id, items[2]?.id])
    expect(stream.shown).toBe(2)
    expect(lastRowOf(items)).toBe(items[2]?.id)
    expect(lastRowOf([entry(5, 'turn.started')])).toBeNull()
  })
})

describe('the phases of a send', () => {
  const phases: readonly [InputState, boolean, Phase][] = [
    ['queued', false, 'pending'],
    ['sent', false, 'held'],
    ['applied', false, 'applied'],
    ['applied', true, 'queued'],
    ['refused', false, 'refused'],
    ['rejected', false, 'refused'],
    ['not_taken', false, 'refused'],
    ['unknown', false, 'unknown']
  ]

  it.each(phases)('reads state %s (queued by the person: %s) as %s', (state, queued, phase) => {
    expect(phaseOf({ state, shown: { after: null, files: false, queued } })).toBe(phase)
  })

  it('reads as done only for an applied send, and for no other of the seven states', () => {
    const states: readonly InputState[] = ['queued', 'sent', 'applied', 'refused', 'rejected', 'not_taken', 'unknown']
    const done = states.filter((state) => readsAsDone(phaseOf({ state })))
    expect(done).toEqual(['applied'])
  })

  it('says nothing for an applied send and something different for every other phase', () => {
    expect(phaseWords('applied')).toBeNull()
    const words = (['pending', 'held', 'queued', 'refused', 'unknown'] as const).map(phaseWords)
    expect(words).toEqual(['Sending…', 'Received by the host', 'Sent to the agent’s queue.', 'Not sent.', 'Not sure it was sent.'])
    expect(new Set(words).size).toBe(words.length)
  })

  it('ends the pending display for a held send, a refusal and an unknown outcome', () => {
    for (const state of ['sent', 'refused', 'rejected', 'not_taken', 'unknown'] as const) {
      expect(phaseOf({ state })).not.toBe('pending')
    }
  })
})

describe('where a send stands among the host’s rows', () => {
  const items = log(5)
  const rowIds = items.map((item) => item.id)

  it('sits right after the row it followed', () => {
    const rows = buildStream(items, [send('own-1', 'applied', { after: rowIds[2] })], FIRST_VIEW, null).rows
    expect(idsOf(rows)).toEqual([rowIds[0], rowIds[1], rowIds[2], 'own-1', rowIds[3], rowIds[4]])
  })

  it('keeps sends after one row in the order they were made', () => {
    const rows = buildStream(
      items,
      [send('a', 'applied', { after: rowIds[4] }), send('b', 'sent', { after: rowIds[4] })],
      FIRST_VIEW,
      null
    ).rows
    expect(idsOf(rows).slice(-2)).toEqual(['a', 'b'])
  })

  it('stands a send made before the log held a row at the start, and keeps it there once it is applied', () => {
    for (const state of ['queued', 'applied'] as const) {
      const rows = buildStream(items, [send('first', state, { after: null })], FIRST_VIEW, null).rows
      expect(idsOf(rows)[0]).toBe('first')
    }
  })

  it('does not draw a settled send whose row is out of the window, until the row is in it', () => {
    const many = log(PAGE + 20)
    const first = many[0]?.id ?? ''
    const sends = [send('old', 'applied', { after: first })]
    expect(idsOf(buildStream(many, sends, FIRST_VIEW, null).rows)).not.toContain('old')
    const wider = showEarlier(many.map((item) => item.id), FIRST_VIEW)
    expect(idsOf(buildStream(many, sends, wider, null).rows)).toContain('old')
  })

  it('draws an unsettled send whose row is out of the window at the end', () => {
    const many = log(PAGE + 20)
    const first = many[0]?.id ?? ''
    for (const state of ['queued', 'sent', 'refused', 'unknown'] as const) {
      const rows = buildStream(many, [send('open', state, { after: first })], FIRST_VIEW, null).rows
      expect(idsOf(rows).at(-1)).toBe('open')
    }
  })

  it('treats a send made before the log held a row as out of the window when the window does not reach the log’s start', () => {
    const many = log(PAGE + 20)
    expect(idsOf(buildStream(many, [send('early', 'applied', { after: null })], FIRST_VIEW, null).rows)).not.toContain('early')
    expect(idsOf(buildStream(many, [send('early', 'unknown', { after: null })], FIRST_VIEW, null).rows).at(-1)).toBe('early')
  })

  it('puts a record with no display data at the end while it is not settled, and draws none when it is', () => {
    const open = buildStream(items, [send('old', 'unknown', { shown: false })], FIRST_VIEW, null).rows
    expect(idsOf(open).at(-1)).toBe('old')
    const done = buildStream(items, [send('old', 'applied', { shown: false })], FIRST_VIEW, null).rows
    expect(idsOf(done)).not.toContain('old')
  })

  it('draws a send that an earlier run left only while it is not settled, and every other send as before', () => {
    const after = items[1]?.id ?? null
    const drawn = (own: OwnSend) => idsOf(buildStream(items, [own], FIRST_VIEW, null).rows).includes(own.localId)
    for (const state of ['queued', 'sent', 'unknown', 'refused'] as const) {
      expect(drawn(send('kept', state, { after, restored: true })), `a kept send in the state ${state} is drawn`).toBe(true)
    }
    expect(drawn(send('kept', 'applied', { after, restored: true })), 'a kept send that was applied is not drawn').toBe(false)
    expect(drawn(send('kept', 'applied', { after, restored: true, queued: true })), 'nor one that the host queued').toBe(false)
    expect(drawn(send('kept', 'applied', { after: null, restored: true })), 'nor one that stood at the start').toBe(false)
    expect(drawn(send('fresh', 'applied', { after })), 'a send made in this run stays drawn once applied').toBe(true)
    expect(drawn(send('fresh', 'applied', { after, queued: true })), 'and so does one that the host queued').toBe(true)
  })

  it('draws no row for an interrupt, and one for a send with files and no words', () => {
    const interrupt: OwnSend = { localId: 'stop', text: '', state: 'applied', error: null, createdAtMs: 1 }
    const files = send('files', 'sent', { text: '', files: true })
    const rows = buildStream(items, [interrupt, files], FIRST_VIEW, null).rows
    expect(idsOf(rows)).toContain('files')
    expect(idsOf(rows)).not.toContain('stop')
    expect(rows.find((row) => row.id === 'files')).toMatchObject({ kind: 'own', files: true, text: '' })
  })

  it('never places a send by matching its words with a row’s', () => {
    const same = [entry(1, 'message', 'hello there')]
    const rows = buildStream(same, [send('mine', 'applied', { text: 'hello there', after: null })], FIRST_VIEW, null).rows
    expect(idsOf(rows)).toEqual(['mine', same[0]?.id])
  })

  it('carries the host’s reason for a refusal and for no other phase', () => {
    const refused: OwnSend = { ...send('r', 'refused'), error: { code: 'REFUSED', message: 'the session moved on' } }
    const unknown: OwnSend = { ...send('u', 'unknown'), error: { code: 'X', message: 'ignored' } }
    const rows = buildStream(items, [refused, unknown], FIRST_VIEW, null).rows
    expect(rows.find((row) => row.id === 'r')).toMatchObject({ phase: 'refused', reason: 'the session moved on' })
    expect(rows.find((row) => row.id === 'u')).toMatchObject({ phase: 'unknown', reason: null })
  })

  it('says a send went to an earlier conversation by its instance, and not by a binding revision alone', () => {
    const now = { applicationInstanceId: 'a', agentBindingRevision: '2' }
    const aimed = (applicationInstanceId: string | null, agentBindingRevision: string | null): OwnSend => ({
      ...send('s', 'applied'),
      sentTo: { applicationInstanceId, agentBindingRevision }
    })
    const earlier = (own: OwnSend, aim: typeof now | null) =>
      buildStream(items, [own], FIRST_VIEW, aim).rows.find((row) => row.id === 's')
    expect(earlier(aimed('a', '2'), now)).toMatchObject({ earlier: false })
    expect(earlier(aimed('b', '2'), now)).toMatchObject({ earlier: true })
    // The revision changes for the execution's owner too, so it does not say that the conversation changed.
    expect(earlier(aimed('a', '1'), now)).toMatchObject({ earlier: false })
    expect(earlier(aimed('a', '1'), null)).toMatchObject({ earlier: false })
    expect(earlier(aimed(null, '1'), now)).toMatchObject({ earlier: false })
  })
})

describe('the messages that the control for new messages counts', () => {
  const kinds = ['message', 'turn.ended', 'tool.finished', 'message', 'tool.failed', 'status.changed', 'turn.ended']
  const stream = buildStream(
    kinds.map((kind, index) => entry(index, kind)),
    [],
    FIRST_VIEW,
    null
  )

  it('marks the rows that are messages of the agent, and no other', () => {
    expect([...stream.messages]).toEqual([stream.ids[0], stream.ids[3]])
  })

  it.each([
    [0, 2],
    [1, 1],
    [3, 1],
    [4, 0],
    [7, 0],
    [9, 0]
  ])('counts, after %i rows were known, %i messages and no end of a turn, tool or other row', (known, count) => {
    expect(freshOf(stream.ids, stream.messages, known)).toBe(count)
  })
})

describe('the window of the host’s rows', () => {
  const many = log(450)
  const ids = many.map((item) => item.id)

  it('draws the last 80 host rows, and own rows count toward no number', () => {
    const sends = Array.from({ length: 30 }, (_, index) => send(`own-${String(index)}`, 'applied', { after: ids.at(-1) ?? null }))
    const stream = buildStream(many, sends, FIRST_VIEW, null)
    expect(stream.shown).toBe(PAGE)
    expect(stream.rows.filter((row) => row.kind !== 'own')).toHaveLength(PAGE)
    expect(stream.rows).toHaveLength(PAGE + 30)
    expect(startOf(ids, FIRST_VIEW)).toBe(450 - PAGE)
  })

  it('adds 80 rows for each press of Show earlier, up to 400, and then says the rest stays on the computer', () => {
    let view: View = FIRST_VIEW
    const shown: number[] = []
    const says: string[] = []
    for (let press = 0; press < MOST_PAGES + 2; press += 1) {
      shown.push(buildStream(many, [], view, null).shown)
      says.push(earlierOf(ids, view))
      view = showEarlier(ids, view)
    }
    expect(shown).toEqual([80, 160, 240, 320, 400, 400, 400])
    expect(says).toEqual(['more', 'more', 'more', 'more', 'limit', 'limit', 'limit'])
  })

  it('says nothing is above it where the log is wholly drawn, and Show earlier then changes nothing', () => {
    const few = log(30).map((item) => item.id)
    expect(earlierOf(few, FIRST_VIEW)).toBe('none')
    expect(showEarlier(few, FIRST_VIEW)).toBe(FIRST_VIEW)
  })

  it('moves its start only while the reader follows the end', () => {
    const small = log(100)
    const some = small.map((item) => item.id)
    const reading = pin(some, FIRST_VIEW)
    const startThen = startOf(some, reading)
    const more = [...small, ...log(40).map((item, index) => entry(1000 + index))]
    const moreIds = more.map((item) => item.id)
    expect(startOf(moreIds, reading)).toBe(startThen)
    expect(startOf(moreIds, unpin(reading))).toBe(more.length - PAGE)
  })

  it('draws the rows that arrive while the reader is above, so that none above them leaves', () => {
    const small = log(100)
    const reading = pin(small.map((item) => item.id), FIRST_VIEW)
    const more = [...small, ...Array.from({ length: 50 }, (_, index) => entry(1000 + index))]
    const stream = buildStream(more, [], reading, null)
    expect(stream.shown).toBe(more.length - 20)
    expect(stream.rows[0]?.id).toBe(small[20]?.id)
  })

  it('stops drawing arrivals above the reader at 400 rows, and keeps the first row they had', () => {
    const full: View = { pages: MOST_PAGES, pinned: null }
    const start = log(450)
    const reading = pin(start.map((item) => item.id), full)
    const held = start[50]?.id
    expect(buildStream(start, [], reading, null).shown).toBe(MOST_PAGES * PAGE)
    const counts: number[] = []
    let grown = start
    for (let round = 0; round < 3; round += 1) {
      grown = [...grown, ...Array.from({ length: 40 }, (_, index) => entry(1000 + round * 40 + index))]
      const stream = buildStream(grown, [], reading, null)
      counts.push(stream.shown)
      expect(stream.rows.filter((row) => row.kind !== 'own')).toHaveLength(MOST_PAGES * PAGE)
      expect(stream.rows[0]?.id).toBe(held)
      expect(stream.rows.at(-1)?.id).toBe(start[449]?.id)
    }
    expect(counts).toEqual([400, 400, 400])
    // The press of New messages unpins the window, and the newest row is then the last one drawn.
    const following = buildStream(grown, [], unpin(reading), null)
    expect(following.rows.at(-1)?.id).toBe(grown.at(-1)?.id)
    expect(following.shown).toBe(MOST_PAGES * PAGE)
  })

  it('is not at the end at the bottom of a pinned window that stands at its cap with rows behind it', () => {
    const start = log(450)
    const reading = pin(start.map((item) => item.id), { pages: MOST_PAGES, pinned: null })
    const grown = [...start, ...Array.from({ length: 40 }, (_, index) => entry(1000 + index))]
    const grownIds = grown.map((item) => item.id)
    expect(rowsBehind(grownIds, reading)).toBe(40)
    // The pane's bottom: its scroll offset and its height reach the height of what is drawn.
    expect(atEnd(900, 400, 1300)).toBe(true)
    expect(atLogEnd(grownIds, reading, 900, 400, 1300)).toBe(false)
    // The press of New messages unpins the window, and its bottom is then the end of the log.
    expect(rowsBehind(grownIds, unpin(reading))).toBe(0)
    expect(atLogEnd(grownIds, unpin(reading), 900, 400, 1300)).toBe(true)
  })

  it('is at the end at the bottom of a pinned window that draws the last row of the log', () => {
    const small = log(100)
    const reading = pin(small.map((item) => item.id), FIRST_VIEW)
    const grown = [...small, ...Array.from({ length: 50 }, (_, index) => entry(1000 + index))]
    const grownIds = grown.map((item) => item.id)
    expect(rowsBehind(grownIds, reading)).toBe(0)
    expect(atLogEnd(grownIds, reading, 900, 400, 1300)).toBe(true)
    expect(atLogEnd(grownIds, reading, 100, 400, 1300), 'a reader above the bottom is not at the end').toBe(false)
    // A window that grew exactly to its cap holds the last row too: nothing stands behind it.
    const atCap = [...small, ...Array.from({ length: 320 }, (_, index) => entry(2000 + index))]
    expect(rowsBehind(atCap.map((item) => item.id), reading)).toBe(0)
  })

  it('lets a pinned window below 400 rows grow with arrivals until it reaches 400', () => {
    const small = log(100)
    const reading = pin(small.map((item) => item.id), FIRST_VIEW)
    const more = [...small, ...Array.from({ length: 500 }, (_, index) => entry(1000 + index))]
    const stream = buildStream(more, [], reading, null)
    expect(stream.shown).toBe(MOST_PAGES * PAGE)
    expect(stream.rows[0]?.id).toBe(small[20]?.id)
    expect(stream.rows.at(-1)?.id).toBe(more[20 + MOST_PAGES * PAGE - 1]?.id)
  })

  it('adds a page above a reader who is above the end, and keeps the first row they had below it', () => {
    const reading = pin(ids, FIRST_VIEW)
    const wider = showEarlier(ids, reading)
    expect(startOf(ids, wider)).toBe(startOf(ids, reading) - PAGE)
  })

  it('falls back to the end where the pinned row is gone', () => {
    expect(startOf(ids, { pages: 1, pinned: 'no-such-row' })).toBe(450 - PAGE)
  })
})

describe('the reader’s place', () => {
  it('follows within 8 px of the end and not beyond', () => {
    expect(atEnd(900, 400, 1300)).toBe(true)
    expect(atEnd(893, 400, 1300)).toBe(true)
    expect(atEnd(891, 400, 1300)).toBe(false)
    expect(atEnd(0, 400, 380)).toBe(true)
  })

  const rowsAt = (heights: readonly number[], top = 0): Placed[] => {
    let at = top
    return heights.map((height, index) => {
      const row = { id: `r${String(index)}`, top: at, bottom: at + height }
      at += height
      return row
    })
  }

  it('holds the first row that reaches into the pane, with how far its top lies from the pane’s top', () => {
    const rows = rowsAt([100, 100, 100], -130)
    expect(anchorOf(rows, 0)).toEqual({ id: 'r1', offset: -30 })
    expect(anchorOf(rows, 400)).toBeNull()
  })

  it('keeps a row’s offset when a row above it grows', () => {
    const before = rowsAt([100, 100, 100], -130)
    const anchor = anchorOf(before, 0)
    expect(anchor).not.toBeNull()
    // The first row grew by 60: every row under it moved down by 60.
    const after = rowsAt([160, 100, 100], -130)
    const delta = scrollFor(anchor ?? { id: '', offset: 0 }, after, 0)
    expect(delta).toBe(60)
    // Scrolled by that much, the anchor row lies where it did.
    expect((after.find((row) => row.id === 'r1')?.top ?? 0) - (delta ?? 0)).toBe(before[1]?.top)
  })

  it('keeps the offset until it would put the entire reflowed message above the pane', () => {
    const held = { id: 'r1', offset: -140 }
    // The message now starts 160 px above the pane. Keep the old offset if it still fits.
    expect(scrollFor(held, rowsAt([80, 200, 600], -240), 0)).toBe(-20)
    expect(scrollFor(held, rowsAt([80, 140, 600], -240), 0)).toBe(-160)
    expect(scrollFor(held, rowsAt([80, 100, 600], -240), 0)).toBe(-160)
  })

  it('moves nothing when no row above changed, and says so when the held row is no longer drawn', () => {
    const rows = rowsAt([100, 100, 100], -130)
    const anchor = anchorOf(rows, 0)
    expect(scrollFor(anchor ?? { id: '', offset: 0 }, rows, 0)).toBe(0)
    expect(scrollFor({ id: 'gone', offset: 3 }, rows, 0)).toBeNull()
  })
})
