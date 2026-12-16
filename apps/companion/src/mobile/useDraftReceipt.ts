import type { Receipt } from '@kalareach/protocol'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useApp } from '../app/state'
import { isHostError } from '../host/port'
import { readOnCadence } from '../app/cadence'
import { readFilePrompt, RECEIPT_READ_FIRST_MS, RECEIPT_READ_LONGEST_MS } from '../app/receipts'
import { PROMPT_METHOD, type Supersession } from '../model/receipt-reads'

type State = 'unknown' | 'failed' | 'held' | 'pending' | 'applied' | 'refused'
type Answer = { key: string; visit: string; state: State; stamp: string; statusOnly: boolean }
type Later = { kind: 'quote'; quote: Supersession | null; stamp: string } | { kind: 'unavailable'; stamp: string }
type Lookup = { key: string; check: () => void; confirm: () => Promise<Later | undefined> }

// A native marker identifies a request, never the text of a separate phone note.
export function useDraftReceipt(
  session: string,
  token: string | null | undefined,
  action: string | null,
  active: boolean,
  applied: boolean,
  identified: boolean,
  onReceipt: (receipt: Receipt, statusOnly: boolean) => void
) {
  const { port, account, openings, uploads, receiptReads } = useApp()
  const cycle = uploads.cycle
  const keyOf = useCallback((id: string) => JSON.stringify([session, token, cycle, id]), [session, token, cycle])
  const [completed, setCompleted] = useState<string | null>(null)
  const remember = useCallback((id: string) => { setCompleted(keyOf(id)) }, [keyOf])
  const key = action ? keyOf(action) : null
  const done = key === completed
  const [answer, setAnswer] = useState<Answer | null>(null)
  const current = useRef<Lookup | null>(null)
  const settle = useRef(onReceipt)
  useEffect(() => { settle.current = onReceipt })

  useEffect(() => {
    if (!active || !key || !token || !action || done) return
    const screen = uploads.promptTurn(session)
    let live = true
    let busy = false
    let wait = RECEIPT_READ_FIRST_MS
    // A sign-out and back in leaves the same account but not the same read: a straddling answer is
    // dropped. Each read takes the account and its change count as it starts, so the next read
    // after the change is made under the new count, as the ordinary reader does.
    const asRead = () => {
      const mark = account.current
      const changes = account.changes
      return () => live && screen.current() && account.current === mark && account.changes === changes &&
        openings.isCurrent(session, token)
    }
    const report = (state: State, statusOnly: boolean, revision?: string) => {
      const stamp = JSON.stringify([key, state, statusOnly, revision])
      setAnswer({ key, visit: keyOf(''), state, statusOnly, stamp })
      return stamp
    }
    const finish = () => {
      remember(action)
      reads.stop()
    }
    let pending = false
    let refusedBefore = false
    const read = async (): Promise<Later | undefined> => {
      const here = asRead()
      if (busy || !here() || document.visibilityState === 'hidden') return
      busy = true
      const changes = account.changes
      const currentRead = () => here() && changes === account.changes
      try {
        const { receipt, statusOnly } = await readFilePrompt(
          port, { session_id: session, action_id: action }, token, () => identified && currentRead()
        )
        if (!currentRead()) return
        if (receipt.action_id !== action || receipt.method_version !== 1 ||
          (receipt.method !== PROMPT_METHOD && receipt.method !== 'agent.prompt.queue')) throw new Error('Invalid prompt receipt')
        const previous = receiptReads.read(action)
        if (!/^[0-9]{1,20}$/.test(receipt.revision) || (previous &&
          (previous.method !== receipt.method || BigInt(previous.revision) > BigInt(receipt.revision)))) {
          throw new Error('Stale receipt')
        }
        // A record that the reads refuse (a revision no host writes, or an older one) is not acted on.
        if (!receiptReads.note(receipt)) throw new Error('Stale receipt')
        pending = receipt.state === 'received' || receipt.state === 'accepted' || receipt.state === 'dispatching'
        if (receipt.state === 'applied') {
          report('applied', statusOnly, receipt.revision)
          finish()
          settle.current(receipt, statusOnly)
        } else if (applied) {
          // A completed prompt gets one cleanup attempt on each new opening.
          finish()
        } else if (receipt.state === 'refused' || receipt.state === 'rejected') {
          report('refused', statusOnly, receipt.revision)
          finish()
          settle.current(receipt, statusOnly)
          await uploads.reconcile(session)
        } else if (receipt.state === 'unknown') {
          const stamp = report('unknown', statusOnly, receipt.revision)
          settle.current(receipt, statusOnly)
          return { kind: 'quote', stamp, quote: receipt.method === PROMPT_METHOD
            ? { action_id: action, revision: receipt.revision } : null }
        } else {
          report('pending', statusOnly, receipt.revision)
          settle.current(receipt, statusOnly)
        }
      } catch (failure) {
        if (!currentRead()) return
        if (applied) finish()
        else {
          // The host's refusal is final while the phone still checks the draft: the host is not working.
          const held = isHostError(failure) && failure.heldRefusal === true
          // A later read that fails for another reason does not unsay a refusal the phone verified.
          if (held) refusedBefore = true
          if (pending && !held) return
          pending = false
          if (held) receiptReads.stopProcessing(action)
          return { kind: 'unavailable', stamp: report(refusedBefore ? 'held' : 'failed', false) }
        }
      } finally {
        busy = false
      }
    }
    const reads = readOnCadence(async () => { await read() }, () => {
      const gap = wait
      wait = Math.min(wait * 2, RECEIPT_READ_LONGEST_MS)
      return gap
    })
    current.current = { key, check: reads.now, confirm: read }
    reads.now()
    return () => {
      live = false
      reads.stop()
      current.current = null
    }
  }, [account, action, active, applied, done, identified, key, keyOf, openings, port, receiptReads, remember, session, token, uploads])

  // The marker can disappear as the host confirms it. Keep the result for
  // the editor that was already open in this visit.
  const result = answer?.visit === keyOf('') &&
    (answer.key === key || (key === null && answer.key === completed)) ? answer : null
  const state = result?.state
  const held = key !== null && !done
  return {
    remember, held, result,
    canCheck: held && active,
    canReview: held && active && (state === 'failed' || state === 'held'),
    canRelease: held && active && state === 'unknown',
    warning: !held ? null : !active ? 'The earlier prompt is unconfirmed. Reopen with permission to check it.'
      : state === undefined ? 'Checking the saved files.' : state === 'pending'
      ? 'The host is still processing the earlier prompt.' : state === 'held'
      ? 'The host refused the earlier prompt. Its draft is still being checked.'
      : 'The earlier prompt is unconfirmed. Sending again could run it twice.',
    check: () => { if (current.current?.key === key) current.current.check() },
    confirm: () => current.current?.key === key ? current.current.confirm() : Promise.resolve(undefined)
  }
}
