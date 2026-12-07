/**
 * Which one answer of an approval takes the strong look on the phone: only where the table names the
 * package's digest and the request's method, the request offers both answers of the pair, and the
 * sheet shows all that the agent sent, holds no lock and can be answered. Every other request keeps
 * every answer neutral, in the order the agent offered them. The digest and the method of each case
 * are read from the table, so a package upgrade moves one file.
 */

import { describe, expect, it } from 'vitest'

import table from '../../src/mobile/approval-emphasis/answers.json'
import { chooseEmphasis, readTable, type Choice } from '../../src/mobile/approval-emphasis/choose'

interface Entry {
  digest: string
  publisher: string
  name: string
  version: string
  methods: Record<string, Record<string, string>>
}

const entries = table.packages as unknown as readonly Entry[]

function entryOf(name: string, version: string): Entry {
  const found = entries.find((entry) => entry.name === name && entry.version === version)
  if (found === undefined) throw new Error(`the table has no entry for ${name} ${version}`)
  return found
}

function clone(entry: Entry): Entry {
  return JSON.parse(JSON.stringify(entry)) as Entry
}

const CODEX = entryOf('codex', '0.4.0')
const GEMINI = entryOf('gemini-cli', '0.5.0')
const METHODS = Object.keys(CODEX.methods)
const METHOD = METHODS.at(0) ?? ''
/** The four answers the Codex package offers, as the phone gets them. */
const DECISIONS = ['accept', 'accept-for-session', 'decline', 'decline-and-stop']
const NEUTRAL = { kind: 'neutral', ids: DECISIONS }

function choice(over: Partial<Choice> = {}): Choice {
  return {
    digest: CODEX.digest,
    method: METHOD,
    decisions: DECISIONS,
    sourceWhole: true,
    locked: false,
    answerable: true,
    ...over
  }
}

function methodsOf(entry: Entry): Record<string, string> {
  const methods = entry.methods[METHOD]
  if (methods === undefined) throw new Error(`the entry for ${entry.name} holds no method ${METHOD}`)
  return methods
}

function withEntries(...packages: unknown[]): unknown {
  return { version: 1, packages }
}

describe('the strong answer of an approval on the phone', () => {
  it('gives the bundled Codex package its pair for each method, with the other answers above in the data order', () => {
    expect(METHODS.length).toBeGreaterThan(0)
    for (const method of METHODS) {
      expect(chooseEmphasis(choice({ method }))).toEqual({
        kind: 'pair',
        allowOnce: 'accept',
        refuse: 'decline',
        above: ['accept-for-session', 'decline-and-stop']
      })
    }
  })

  it('gives the same pair and keeps the data order above when the answers come in another order', () => {
    const decisions = ['decline-and-stop', 'decline', 'accept-for-session', 'accept']
    const result = chooseEmphasis(choice({ decisions }))
    expect(result).toEqual({
      kind: 'pair',
      allowOnce: 'accept',
      refuse: 'decline',
      above: ['decline-and-stop', 'accept-for-session']
    })
    if (result.kind !== 'pair') throw new Error('the request offers its pair')
    expect([result.allowOnce, result.refuse, ...result.above].sort()).toEqual([...decisions].sort())
  })

  it('keeps every answer neutral at another digest with the same names', () => {
    expect(chooseEmphasis(choice()).kind).toBe('pair')
    const other = `${CODEX.digest.startsWith('A') ? 'B' : 'A'}${CODEX.digest.slice(1)}`
    expect(other).not.toBe(CODEX.digest)
    expect(chooseEmphasis(choice({ digest: other }))).toEqual(NEUTRAL)
  })

  it('keeps every answer neutral for another bundled package that offers a decision named accept', () => {
    expect(chooseEmphasis(choice()).kind).toBe('pair')
    expect(GEMINI.digest).not.toBe(CODEX.digest)
    expect(chooseEmphasis(choice({ digest: GEMINI.digest }))).toEqual(NEUTRAL)
  })

  it('keeps every answer neutral for a method the entry does not hold', () => {
    expect(chooseEmphasis(choice()).kind).toBe('pair')
    const method = 'item/permissions/requestApproval'
    expect(METHODS).not.toContain(method)
    expect(chooseEmphasis(choice({ method }))).toEqual(NEUTRAL)
  })

  it('keeps every answer neutral for a request with no digest', () => {
    expect(chooseEmphasis(choice()).kind).toBe('pair')
    expect(chooseEmphasis(choice({ digest: null }))).toEqual(NEUTRAL)
  })

  it('keeps every answer neutral for the digest in upper case', () => {
    expect(chooseEmphasis(choice()).kind).toBe('pair')
    const upper = CODEX.digest.toUpperCase()
    expect(upper).not.toBe(CODEX.digest)
    expect(chooseEmphasis(choice({ digest: upper }))).toEqual(NEUTRAL)
  })

  it('keeps every answer neutral when the source is cut', () => {
    expect(chooseEmphasis(choice()).kind).toBe('pair')
    expect(chooseEmphasis(choice({ sourceWhole: false }))).toEqual(NEUTRAL)
  })

  it('keeps every answer neutral while a lock holds the answers', () => {
    expect(chooseEmphasis(choice()).kind).toBe('pair')
    expect(chooseEmphasis(choice({ locked: true }))).toEqual(NEUTRAL)
  })

  it('keeps every answer neutral for a request that cannot be answered here', () => {
    expect(chooseEmphasis(choice()).kind).toBe('pair')
    expect(chooseEmphasis(choice({ answerable: false }))).toEqual(NEUTRAL)
  })

  it('keeps every answer neutral when accept is missing', () => {
    expect(chooseEmphasis(choice()).kind).toBe('pair')
    const decisions = ['accept-for-session', 'decline', 'decline-and-stop']
    expect(chooseEmphasis(choice({ decisions }))).toEqual({ kind: 'neutral', ids: decisions })
  })

  it('keeps every answer neutral when decline is missing', () => {
    expect(chooseEmphasis(choice()).kind).toBe('pair')
    const decisions = ['accept', 'accept-for-session', 'decline-and-stop']
    expect(chooseEmphasis(choice({ decisions }))).toEqual({ kind: 'neutral', ids: decisions })
  })

  it('keeps every answer neutral when one answer is offered twice', () => {
    expect(chooseEmphasis(choice()).kind).toBe('pair')
    const twiceAllowed = ['accept', 'accept-for-session', 'accept', 'decline', 'decline-and-stop']
    expect(chooseEmphasis(choice({ decisions: twiceAllowed }))).toEqual({ kind: 'neutral', ids: twiceAllowed })
    const twiceRefused = ['accept', 'decline', 'accept-for-session', 'decline', 'decline-and-stop']
    expect(chooseEmphasis(choice({ decisions: twiceRefused }))).toEqual({ kind: 'neutral', ids: twiceRefused })
  })
})

describe('the table of strong answers', () => {
  it('holds no entry that breaks its form, and one entry for each digest', () => {
    const read = readTable(table)
    expect(read.refused).toEqual([])
    const digests = entries.map((entry) => entry.digest)
    expect(new Set(digests).size).toBe(digests.length)
    const withMethods = entries.filter((entry) => Object.keys(entry.methods).length > 0)
    expect([...read.strong.keys()]).toEqual(withMethods.map((entry) => entry.digest))
    expect(read.strong.has(CODEX.digest)).toBe(true)
    expect(read.strong.has(GEMINI.digest)).toBe(false)
  })

  it('counts an entry that breaks the form as absent', () => {
    expect(readTable(withEntries(CODEX)).strong.has(CODEX.digest)).toBe(true)

    const thirdMember = clone(CODEX)
    methodsOf(thirdMember).extra = 'accept-for-session'
    const sameName = clone(CODEX)
    methodsOf(sameName).refuse = methodsOf(sameName).allow_once ?? ''
    const emptyName = clone(CODEX)
    methodsOf(emptyName).refuse = ''
    const tooShort = { ...CODEX, digest: CODEX.digest.slice(0, 42) }
    const padded = { ...CODEX, digest: `${CODEX.digest}=` }
    const notCanonical = { ...CODEX, digest: `${CODEX.digest.slice(0, 42)}B` }
    const extraMember = { ...CODEX, strong: true }
    const noMethods = { ...CODEX, methods: null }
    for (const broken of [thirdMember, sameName, emptyName, tooShort, padded, notCanonical, extraMember, noMethods]) {
      const read = readTable(withEntries(broken))
      expect(read.strong.size).toBe(0)
      expect(read.refused).toHaveLength(1)
    }

    const twice = readTable(withEntries(CODEX, clone(CODEX)))
    expect(twice.strong.size).toBe(0)
    expect(twice.refused).toHaveLength(2)
  })

  it('reads no table that is not version 1', () => {
    expect(readTable({ version: 2, packages: [CODEX] }).strong.size).toBe(0)
    expect(readTable({ packages: [CODEX] }).strong.size).toBe(0)
    expect(readTable(null).strong.size).toBe(0)
  })
})
