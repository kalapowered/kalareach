import type { Receipt } from '@kalareach/protocol'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useApp } from '../app/state'
import { readOnCadence } from '../app/cadence'
import { RECEIPT_READ_FIRST_MS, RECEIPT_READ_LONGEST_MS } from '../app/receipts'
import { PROMPT_METHOD, type Supersession } from '../model/receipt-reads'

type State = 'unknown' | 'failed' | 'pending'
type Later = { kind: 'quote'; quote: Supersession | null } | { kind: 'unavailable' }
type Lookup = { key: string; check: () => void; confirm: () => Promise<Later | undefined> }

// A native marker identifies a request, never the text of a separate phone note.
export function useDraftReceipt(
  session: string,
  token: string | null | undefined,
  action: string | null,
  active: boolean,
  applied: boolean,
  onReceipt: (receipt: Receipt) => void
) {
  const { port, account, openings, uploads, receiptReads } = useApp()
  const cycle = uploads.cycle
  const keyOf = useCallback((id: string) => JSON.stringify([session, token, cycle, id]), [session, token, cycle])
  const [completed, setCompleted] = useState<string | null>(null)
  const remember = useCallback((id: string) => { setCompleted(keyOf(id)) }, [keyOf])
  const key = action ? keyOf(action) : null
  const done = key === completed
  const [answer, setAnswer] = useState<{ key: string; state: State } | null>(null)
  const current = useRef<Lookup | null>(null)
  const settle = useRef(onReceipt)
  useEffect(() => { settle.current = onReceipt })

  useEffect(() => {
    if (!active || !key || !token || !action || done) return
    const mark = account.current
    const screen = uploads.promptTurn(session)
    let live = true
    let busy = false
    let wait = RECEIPT_READ_FIRST_MS
    const here = () => live && screen.current() && account.current === mark && openings.isCurrent(session, token)
    const finish = () => {
      remember(action)
      reads.stop()
    }
    const read = async (): Promise<Later | undefined> => {
      if (busy || !here() || document.visibilityState === 'hidden') return
      busy = true
      try {
        const { receipt } = await port.actionRead({ session_id: session, action_id: action }, token, 'pairedDraft')
        if (!here()) return
        if (receipt.action_id !== action || receipt.method_version !== 1 ||
          (receipt.method !== PROMPT_METHOD && receipt.method !== 'agent.prompt.queue')) throw new Error('Invalid prompt receipt')
        const previous = receiptReads.read(action)
        if (!/^[0-9]{1,20}$/.test(receipt.revision) || (previous &&
          (previous.method !== receipt.method || BigInt(previous.revision) > BigInt(receipt.revision)))) {
          throw new Error('Stale receipt')
        }
        receiptReads.note(receipt)
        if (receipt.state === 'applied') {
          finish()
          settle.current(receipt)
        } else if (applied) {
          // A completed prompt gets one cleanup attempt on each new opening.
          finish()
        } else if (receipt.state === 'refused' || receipt.state === 'rejected') {
          finish()
          settle.current(receipt)
          await uploads.reconcile(session)
        } else if (receipt.state === 'unknown') {
          setAnswer({ key, state: 'unknown' })
          settle.current(receipt)
          return { kind: 'quote', quote: receipt.method === PROMPT_METHOD
            ? { action_id: action, revision: receipt.revision } : null }
        } else {
          setAnswer({ key, state: 'pending' })
          settle.current(receipt)
        }
      } catch {
        if (!here()) return
        if (applied) finish()
        else {
          setAnswer({ key, state: 'failed' })
          return { kind: 'unavailable' }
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
  }, [account, action, active, applied, done, key, openings, port, receiptReads, remember, session, token, uploads])

  const state = answer?.key === key ? answer.state : null
  const held = key !== null && !done
  return {
    remember, held,
    canCheck: held && active,
    canReview: held && active && state === 'failed',
    canRelease: held && active && state === 'unknown',
    warning: !held ? null : !active ? 'The earlier prompt is unconfirmed. Reopen with permission to check it.'
      : state === null ? 'Checking the saved files.' : state === 'pending'
      ? 'The host is still processing the earlier prompt.'
      : 'The earlier prompt is unconfirmed. Sending again could run it twice.',
    check: () => { if (current.current?.key === key) current.current.check() },
    confirm: () => current.current?.key === key ? current.current.confirm() : Promise.resolve(undefined)
  }
}
