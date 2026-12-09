/**
 * What the phone says to a screen reader about a session, with one speaker for each fact.
 *
 * Each caller of the announcement hook is a speaker of its own, so a table of fact keys alone removes
 * no double: the rule is that a fact has ONE speaker, and the words that stand on the screen for it
 * are not live. The phrases here are fixed and never carry the words of a message, an approval or a
 * path; what a notice says in full stands in its own notice.
 */

import { useCallback, useEffect, useId, useRef } from 'react'

import { useAnnouncer } from '../../components/announcements'
import { useNeedsYouKeys } from '../model/needs-you-reader'
import { phaseOf, type OwnSend } from '../model/stream'
import { newKeys } from '../model/waiting-keys'

/** The facts a session says, and the fixed words for each. */
export const SESSION_FACTS = {
  'control-taken': 'You have control of the terminal.',
  'control-ended': 'Control of the terminal ended.',
  'input-held': 'Your input was not sent.',
  'waiting-new': 'Something new needs you.',
  'reply-new': 'New message from the agent.',
  'send-refused': 'Your message was not sent.',
  'send-unknown': 'Not sure your message was sent.'
} as const

export type SessionFact = keyof typeof SESSION_FACTS

/** One speaker in the nearest scope: a function that says words as a paragraph of its own, anew each time. */
function useSpeech(): (words: string) => void {
  const scope = useAnnouncer()
  const speaker = useId()
  const occasion = useRef(0)
  useEffect(
    () => () => {
      scope?.withdraw(speaker)
    },
    [scope, speaker]
  )
  return useCallback(
    (words: string) => {
      if (scope === null) return
      occasion.current += 1
      scope.say(speaker, words, occasion.current)
    },
    [scope, speaker]
  )
}

/**
 * Says `whenOn` each time `on` turns true and `whenOff` each time it turns false: one speaker, so
 * the region holds one paragraph for the state, the newest. The value at the first drawing is the
 * baseline: a state that was already there when the screen came says nothing.
 */
export function useSessionSay(on: boolean, whenOn: SessionFact, whenOff: SessionFact | null = null): void {
  const say = useSpeech()
  const before = useRef<boolean | null>(null)
  useEffect(() => {
    const was = before.current
    before.current = on
    if (was === null || was === on) return
    const fact = on ? whenOn : whenOff
    if (fact !== null) say(SESSION_FACTS[fact])
  }, [on, whenOn, whenOff, say])
}

/**
 * Says a new thing that waits for the person, once. What the shell holds is the identity of each
 * waiting thing, so one thing replaced by another at the same count is said too; the first
 * snapshot, and the first after a failed read, say nothing.
 */
export function useSayNewWaiting(): void {
  useSayNewKeys(useNeedsYouKeys())
}

/** Says `SESSION_FACTS['waiting-new']` once for each snapshot of `keys` that holds a key the one before did not. */
export function useSayNewKeys(keys: readonly string[] | null): void {
  const say = useSpeech()
  const before = useRef<readonly string[] | null>(null)
  useEffect(() => {
    const fresh = newKeys(before.current, keys)
    before.current = keys
    if (fresh.length > 0) say(SESSION_FACTS['waiting-new'])
  }, [keys, say])
}

/**
 * Says that the agent has a new message, once, whatever view the person is on. `newest` is the
 * identity of the last message of the host's log; a log that gains several at once says it once, and
 * a log that gains older entries at its start says nothing. What the conversation held when it was
 * first read is the baseline: `ready` says that the read has answered, so the first answer is not news.
 */
export function useSayNewReply(newest: string | null, ready: boolean): void {
  const say = useSpeech()
  const before = useRef<{ readonly newest: string | null } | null>(null)
  useEffect(() => {
    if (!ready) return
    const was = before.current
    before.current = { newest }
    if (was === null || newest === null || newest === was.newest) return
    say(SESSION_FACTS['reply-new'])
  }, [newest, ready, say])
}

/**
 * Says that a send the host had held did not come to be done, once. A refusal that answers the press
 * itself is said by the passing message that the composer shows, which is its one speaker; this says
 * what nothing else does: the later word that a held send was refused, or that nobody can say what
 * became of it. The sends that stand when the screen first draws, and a send that was never held
 * here, say nothing.
 */
export function useSayUnsent(sends: readonly Pick<OwnSend, 'localId' | 'state' | 'shown'>[]): void {
  const say = useSpeech()
  const before = useRef<ReadonlyMap<string, string> | null>(null)
  useEffect(() => {
    const now = new Map(sends.map((send) => [send.localId, phaseOf(send)]))
    const was = before.current
    before.current = now
    if (was === null) return
    let fact: SessionFact | null = null
    for (const [id, phase] of now) {
      if (was.get(id) !== 'held') continue
      if (phase === 'refused') fact = 'send-refused'
      else if (phase === 'unknown' && fact === null) fact = 'send-unknown'
    }
    if (fact !== null) say(SESSION_FACTS[fact])
  }, [sends, say])
}
