/**
 * What the page says of a link item and how it marks the facts' domain: one sentence for every kind of
 * refusal, no reader of a refusal's text, and a host that is drawn only where its facts agree.
 */

import { describe, expect, it } from 'vitest'

import type { LinkFacts, LinkRefusalKind } from '../../src/host/port'
import {
  afterRefusal,
  CANNOT_OPEN,
  hostParts,
  isAddressRefusal,
  NO_LONGER_WAITING,
  refusalWords
} from '../../src/model/link-item'

/** Every kind of refusal, so that a kind added to the contract fails to compile here until it has words. */
const KINDS = {
  not_https: 'address',
  bytes_outside_the_set: 'address',
  unparsable: 'address',
  credentials: 'address',
  bad_label: 'address',
  trailing_dot: 'address',
  ip_address: 'address',
  punycode: 'address',
  unknown_suffix: 'address',
  no_registrable_domain: 'address',
  own_callback: 'address',
  no_address: 'state',
  ended: 'state',
  changed: 'state',
  unreachable: 'state',
  not_an_item: 'state',
  mismatch: 'open',
  busy: 'open',
  no_browser: 'open',
  hand_off_failed: 'open',
  not_built: 'open'
} as const satisfies Record<LinkRefusalKind, 'address' | 'state' | 'open'>

const ALL = Object.keys(KINDS) as LinkRefusalKind[]

function facts(over: Partial<LinkFacts> = {}): LinkFacts {
  return {
    session_id: '8a7b6c50-22bb-4c3d-8e4f-000000000101',
    environment_id: 'e1000000-0000-4000-8000-000000000001',
    question_id: 'b2000000-0000-4000-8000-000000000001',
    revision: '2',
    expires_at_ms: '1763000000000',
    host: 'shop.example.com',
    domain_start: 5,
    domain_end: 16,
    port: null,
    path: '/inbox',
    drawn: 'shop.example.com/inbox',
    ...over
  }
}

describe('the words for a refusal', () => {
  it.each(ALL)('says_one_short_sentence_for_%s_and_never_a_blank', (kind) => {
    const words = refusalWords(kind)
    expect(words.length).toBeGreaterThan(0)
    expect(words.length, 'few words').toBeLessThan(80)
  })

  it('begins_every_refusal_of_the_address_with_the_one_sentence_and_adds_a_reason_only_where_it_helps', () => {
    const address = ALL.filter((kind) => KINDS[kind] === 'address')
    for (const kind of address) {
      expect(isAddressRefusal(kind)).toBe(true)
      expect(refusalWords(kind).startsWith(CANNOT_OPEN)).toBe(true)
    }
    expect(refusalWords('not_https')).toBe(`${CANNOT_OPEN} It is not secure.`)
    expect(refusalWords('unparsable')).toBe(`${CANNOT_OPEN} It is not a web address.`)
    expect(refusalWords('unknown_suffix')).toBe(`${CANNOT_OPEN} It names no known site.`)
    expect(refusalWords('credentials'), 'no second sentence where none helps').toBe(CANNOT_OPEN)
  })

  it('says_nothing_of_the_text_a_refusal_may_still_carry', () => {
    // The contract's refusal can hold a string; the words are made from the kind alone, so none of them
    // holds an address or a path.
    for (const kind of ALL) expect(refusalWords(kind)).not.toMatch(/https?:|\.com|\//)
  })

  it('treats_only_the_refusals_of_state_as_leaving_or_reading_again', () => {
    expect(afterRefusal('ended')).toBe('gone')
    expect(afterRefusal('no_address')).toBe('gone')
    expect(afterRefusal('not_an_item')).toBe('gone')
    expect(refusalWords('ended')).toBe(NO_LONGER_WAITING)
    expect(afterRefusal('changed')).toBe('again')
    expect(afterRefusal('mismatch')).toBe('again')
    for (const kind of ALL.filter((each) => KINDS[each] === 'address')) expect(afterRefusal(kind)).toBe('stays')
    expect(afterRefusal('unreachable')).toBe('stays')
    expect(afterRefusal('hand_off_failed')).toBe('stays')
  })

  it('says_one_sentence_for_a_phone_with_no_default_browser_and_keeps_the_item', () => {
    expect(refusalWords('no_browser')).toBe('This phone has no default browser.')
    expect(isAddressRefusal('no_browser')).toBe(false)
    // The person can choose a browser and press again: the item is not ended.
    expect(afterRefusal('no_browser')).toBe('stays')
  })
})

describe('the host split at the domain the facts mark', () => {
  it('splits_at_the_span_and_never_works_out_a_domain', () => {
    expect(hostParts(facts())).toEqual({ before: 'shop.', domain: 'example.com', after: '' })
    // A host under a private suffix: the facts' span marks the tenant, and the page marks that span.
    const tenant = facts({ host: 'alice.github.io', domain_start: 0, domain_end: 15, drawn: 'alice.github.io/inbox' })
    expect(hostParts(tenant)).toEqual({ before: '', domain: 'alice.github.io', after: '' })
    const inside = facts({ host: 'a.b.example.co.uk', domain_start: 4, domain_end: 17, drawn: 'a.b.example.co.uk/inbox' })
    expect(hostParts(inside)).toEqual({ before: 'a.b.', domain: 'example.co.uk', after: '' })
  })

  it.each([
    ['a span that ends past the host', { domain_end: 40 }],
    ['an empty span', { domain_start: 5, domain_end: 5 }],
    ['a span that begins before the host', { domain_start: -1 }],
    ['a span that is not whole', { domain_end: 10.5 }]
  ])('draws_no_host_for_%s', (_name, over) => {
    expect(hostParts(facts(over))).toBeNull()
  })

  it('draws_no_host_where_the_line_to_open_is_not_the_line_drawn_from_the_parts', () => {
    expect(hostParts(facts({ drawn: 'shop.example.com/other' }))).toBeNull()
    expect(hostParts(facts({ drawn: 'evil.example.net/inbox' }))).toBeNull()
    // A port is part of the line.
    expect(hostParts(facts({ port: 8443, drawn: 'shop.example.com:8443/inbox' }))).not.toBeNull()
    expect(hostParts(facts({ port: 8443 })), 'a line without the port that the facts name').toBeNull()
  })
})
