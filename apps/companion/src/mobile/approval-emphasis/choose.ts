/**
 * Which ONE answer of an approval may take the strong look on the phone.
 *
 * The phone is given each answer's identifier and label and nothing that says what the answer does.
 * `answers.json` is a reviewed table: for a package, named by the digest the host computes of it,
 * and for a request method of that package, it names the one answer that allows this one request and
 * the plain refusal that stands beside it. Nothing else takes the strong look. A package that is not
 * in the table, a new version of one (its digest differs), a method the table does not list for it,
 * and every answer that is not one of the two keep the neutral look in the order the agent offered
 * them.
 *
 * The strong look also needs the sheet to show everything the agent sent, no lock to hold the
 * answers, and the request to be answerable here: a person is never led to press an answer that the
 * sheet has not shown the reason for, or that cannot be pressed.
 *
 * The table is a stopgap that the protocol's own kind of a decision replaces: when a decoder writes
 * what each answer does, the interface reads that and this table goes.
 */

import shipped from './answers.json'

/** The two answers of one method: the answer that allows this one request, and its plain refusal. */
export interface AnswerPair {
  readonly allow_once: string
  readonly refuse: string
}

/** What a reading of the table keeps. */
export interface ReadTable {
  /** For a digest, for a method: the pair that takes the strong look. */
  readonly strong: ReadonlyMap<string, ReadonlyMap<string, AnswerPair>>
  /** The digests of the entries that broke the form and count as absent (the key as written). */
  readonly refused: readonly string[]
}

/** What the sheet knows of one request, and the answers it was offered in the order it got them. */
export interface Choice {
  /** The package's digest, as the request's decoding writes it; null where the request has none. */
  readonly digest: string | null
  /** The method the request names. */
  readonly method: string
  /** The identifier of each answer offered, in the data's order. */
  readonly decisions: readonly string[]
  /** The sheet shows ALL of what the agent sent. */
  readonly sourceWhole: boolean
  /** A lock holds the answers. */
  readonly locked: boolean
  /** The request can be answered here. */
  readonly answerable: boolean
}

/** The look of the answers of one request. */
export type Emphasis =
  | { readonly kind: 'neutral'; readonly ids: readonly string[] }
  | {
      readonly kind: 'pair'
      readonly allowOnce: string
      readonly refuse: string
      /** Every other offered identifier, in the data's order. */
      readonly above: readonly string[]
    }

const BASE64URL = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_'

/**
 * A 32-byte digest in the wire's canonical form: 43 characters of the URL-safe alphabet, no
 * padding, and the last character's two unused bits clear, so one digest has one spelling.
 */
function isCanonicalDigest(text: unknown): text is string {
  if (typeof text !== 'string' || !/^[A-Za-z0-9_-]{43}$/.test(text)) return false
  return BASE64URL.indexOf(text.slice(-1)) % 4 === 0
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function sameMembers(record: Record<string, unknown>, names: readonly string[]): boolean {
  const own = Object.keys(record)
  return own.length === names.length && names.every((name) => own.includes(name))
}

/** The pairs of one entry's methods, or null where the entry breaks the form. */
function readMethods(entry: Record<string, unknown>): ReadonlyMap<string, AnswerPair> | null {
  const { methods } = entry
  if (!isRecord(methods)) return null
  const pairs = new Map<string, AnswerPair>()
  for (const [method, answers] of Object.entries(methods)) {
    if (!isRecord(answers) || !sameMembers(answers, ['allow_once', 'refuse'])) return null
    const { allow_once: allowOnce, refuse } = answers
    if (typeof allowOnce !== 'string' || typeof refuse !== 'string') return null
    if (allowOnce === '' || refuse === '' || allowOnce === refuse) return null
    pairs.set(method, { allow_once: allowOnce, refuse })
  }
  return pairs
}

/**
 * Reads the table. An entry that breaks the form counts as absent: a member it should not have, a
 * member that is missing, two answers that are one name, a digest that is not in the canonical form,
 * or a digest that another entry names too (both count as absent, since neither can be told from
 * the other).
 */
export function readTable(raw: unknown): ReadTable {
  const strong = new Map<string, ReadonlyMap<string, AnswerPair>>()
  const refused: string[] = []
  if (!isRecord(raw) || raw.version !== 1 || !Array.isArray(raw.packages)) {
    return { strong, refused }
  }
  const entries: unknown[] = raw.packages
  const counts = new Map<string, number>()
  for (const entry of entries) {
    if (isRecord(entry) && typeof entry.digest === 'string') {
      counts.set(entry.digest, (counts.get(entry.digest) ?? 0) + 1)
    }
  }
  for (const entry of entries) {
    const digest = isRecord(entry) ? entry.digest : undefined
    const label = typeof digest === 'string' ? digest : '(no digest)'
    const whole =
      isRecord(entry) &&
      sameMembers(entry, ['digest', 'publisher', 'name', 'version', 'methods']) &&
      isCanonicalDigest(digest) &&
      counts.get(digest) === 1 &&
      [entry.publisher, entry.name, entry.version].every((text) => typeof text === 'string')
    const pairs = whole ? readMethods(entry) : null
    if (!whole || pairs === null) {
      refused.push(label)
    } else if (pairs.size > 0) {
      strong.set(digest, pairs)
    }
  }
  return { strong, refused }
}

const SHIPPED = readTable(shipped)

/**
 * The look of one request's answers. `pair` only where the table names the package's digest and
 * this method, the request offers each of the pair's two answers exactly once, the sheet shows all
 * of what the agent sent, no lock holds the answers and the request can be answered here. Anything
 * else is `neutral`. The identifiers of the result are the offered ones, in the data's order, never
 * more and never fewer.
 */
export function chooseEmphasis(input: Choice): Emphasis {
  const neutral: Emphasis = { kind: 'neutral', ids: [...input.decisions] }
  if (input.digest === null) return neutral
  const methods = SHIPPED.strong.get(input.digest)
  const pair = methods?.get(input.method)
  if (pair === undefined) return neutral
  if (!input.sourceWhole) return neutral
  if (input.locked) return neutral
  if (!input.answerable) return neutral
  const once = input.decisions.filter((id) => id === pair.allow_once).length
  const refusal = input.decisions.filter((id) => id === pair.refuse).length
  if (once !== 1 || refusal !== 1) return neutral
  return {
    kind: 'pair',
    allowOnce: pair.allow_once,
    refuse: pair.refuse,
    above: input.decisions.filter((id) => id !== pair.allow_once && id !== pair.refuse)
  }
}
