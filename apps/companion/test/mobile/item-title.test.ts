/**
 * The title of an item is the host's own line, and the rule's words where the host gave none. A line
 * that is empty or holds only white space is none: a heading drawn from it would be empty.
 */

import { describe, expect, it } from 'vitest'

import type { AttentionItem, AttentionReadResult } from '@kalareach/protocol'

import { order, present } from '../../src/model/attention'

const NOW = 1_763_000_000_000

/** The host's real forms of a finished turn's line: a product's sentence, and the one without a product. */
const CODEX_DONE = 'Codex finished a turn'
const AGENT_DONE = 'An agent finished a turn'

/** The rule's own words for finished work, and for a waiting agent. */
const RULE_DONE = 'Finished work is ready to review'
const RULE_WAITS = 'An agent is waiting for you'

/** An item of the rule for finished work, in the form the host raises it, with `summary` as its line. */
function item(summary: string | null): AttentionItem {
  return {
    key: 'attention.review_ready|~0123456789abcdef0123456789abcdef',
    rule: 'attention.review_ready',
    source: 'host_events',
    level: 'notable',
    session_id: '8a7b6c50-22bb-4c3d-8e4f-000000000101',
    summary,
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
    automation: null
  }
}

function inboxOf(items: AttentionItem[]): AttentionReadResult {
  return {
    items,
    more: false,
    dropped: '0',
    gaps: [],
    quiet_hours: null,
    quiet_now: false,
    quiet_hours_provable: true
  }
}

describe('the title of an item is the host’s line, and the rule’s words where there is none', () => {
  it('takes_a_products_sentence_as_it_is', () => {
    expect(present(item(CODEX_DONE), NOW).title).toBe(CODEX_DONE)
    expect(present(item(AGENT_DONE), NOW).title).toBe(AGENT_DONE)
  })

  it('takes_the_rules_words_for_no_line', () => {
    expect(present(item(null), NOW).title).toBe(RULE_DONE)
  })

  it('takes_the_rules_words_for_an_empty_line_and_for_a_line_of_white_space_only', () => {
    for (const empty of ['', ' ', '\n\t  ']) {
      const row = present(item(empty), NOW)
      expect(row.title, `the line ${JSON.stringify(empty)}`).toBe(RULE_DONE)
      // The row tells that the host shared no text, as it does for a line that was withheld.
      expect(row.detail).toBe(present(item(null), NOW).detail)
      expect(row.announcement).toContain(RULE_DONE)
    }
  })

  it('does_the_same_for_every_rule_and_in_the_order_the_inbox_is_shown', () => {
    const waiting: AttentionItem = { ...item(''), rule: 'attention.agent_waiting' }
    expect(present(waiting, NOW).title).toBe(RULE_WAITS)
    expect(order(inboxOf([item('')]), NOW)[0]?.title).toBe(RULE_DONE)
  })
})
