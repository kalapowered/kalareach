/**
 * The kinds of pairing failure that native code sends, and the words the page has for each.
 *
 * Native code and the page keep two lists of the same kinds, and the bridge passes a failure on
 * without checking its kind. A kind that native code sends and the page has no words for would
 * leave the pairing screen with nothing to say. This reads the client crate's own list, the one
 * its compiler keeps complete, and holds the page to it: every kind it sends is a kind the page
 * names and has words and a next action for, in both modes. Forward direction only: a page kind
 * that native code does not send is not an error here.
 */

import { describe, expect, it } from 'vitest'

import type { FailureSubject } from '../src/pairing/words'
import { failureWords } from '../src/pairing/words'

import failureSource from '../../../crates/kr-client/src/pairing/failure.rs?raw'
import portSource from '../src/host/port.ts?raw'

/** The name a kind is sent as: its name in the crate's `Said` list, in snake case. */
function wireName(said: string): string {
  let name = ''
  for (const [index, letter] of [...said].entries()) {
    if (index > 0 && letter >= 'A' && letter <= 'Z') name += '_'
    name += letter.toLowerCase()
  }
  return name
}

/** The kinds native code sends: the arms of `impl Said for FailureKind`, which has no wildcard. */
function nativeKinds(): string[] {
  const start = failureSource.indexOf('impl Said for FailureKind {')
  const end = failureSource.indexOf('\n}\n', start)
  expect(start, 'the list of kinds in the client crate is found').toBeGreaterThanOrEqual(0)
  const arms = failureSource.slice(start, end)
  const names = [...arms.matchAll(/=>\s*"([A-Za-z0-9_]+)"/g)].map((arm) => wireName(arm[1] ?? ''))
  // Every arm yields a name: an arm the pattern cannot read would drop a kind from the check.
  expect(names.length, 'every arm of the list gives a name').toBe((arms.match(/=>/g) ?? []).length)
  return names
}

/** The kinds the page's `FailureKind` names. */
function pageKinds(): string[] {
  const union = /export type FailureKind =([\s\S]*?)\n\n/.exec(portSource)
  expect(union, 'the page names its kinds in one union').not.toBeNull()
  const members = union?.[1] ?? ''
  const names = [...members.matchAll(/'([A-Za-z0-9_]+)'/g)].map((member) => member[1] ?? '')
  // Every member of the union gives a name, for the same reason.
  expect(names.length, 'every member of the union gives a name').toBe((members.match(/\|/g) ?? []).length)
  return names
}

describe('the kinds of pairing failure that native code sends', () => {
  it('are each a kind the page names', () => {
    const sent = nativeKinds()
    expect(sent.length).toBeGreaterThan(0)
    expect(pageKinds().length).toBeGreaterThan(0)
    expect(sent.filter((kind) => !pageKinds().includes(kind))).toEqual([])
  })

  it('each have a sentence and a next action on the page, for a code and for a direct invitation', () => {
    const sent = nativeKinds()
    expect(sent.length).toBeGreaterThan(0)
    const without: string[] = []
    for (const kind of sent) {
      // A kind of the managed relay service carries a wait; the others carry none, and ignore it.
      const subject = { kind, retry_after_seconds: 90 } as unknown as FailureSubject
      for (const mode of ['code', 'direct'] as const) {
        try {
          const words = failureWords(subject, 'reach.kala.to', mode)
          if (typeof words.sentence !== 'string' || words.sentence === '' || !words.action) {
            without.push(`${kind} (${mode})`)
          }
        } catch {
          without.push(`${kind} (${mode})`)
        }
      }
    }
    expect(without).toEqual([])
  })
})
