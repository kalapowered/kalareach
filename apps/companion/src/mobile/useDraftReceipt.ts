import { useCallback, useEffect, useRef, useState } from 'react'
import { useApp } from '../app/state'
import { readOnCadence } from '../app/cadence'
import { RECEIPT_READ_FIRST_MS, RECEIPT_READ_LONGEST_MS } from '../app/receipts'
import { PROMPT_METHOD, type Supersession } from '../model/receipt-reads'

type State = 'unknown' | 'failed' | 'pending'
type Later = { kind: 'quote'; quote: Supersession | null }
type Lookup = { key: string; check: () => void; confirm: () => Promise<Later | undefined> }

// A native marker identifies a request, never the text of a separate phone note.
export function useDraftReceipt(
  session: string,
  token: string | null | undefined,
  action: string | null,
  active: boolean,
  applied: boolean,
  onApplied: (id: string) => void
) {
  const { port, account, openings, uploads, receiptReads } = useApp()
  const cycle = uploads.cycle
  const keyOf = useCallback((id: string) => JSON.stringify([session, token, cycle, id]), [session, token, cycle])
  const [completed, setCompleted] = useState<string | null>(null)
  const remember = useCallback((id: string) => { setCompleted(keyOf(id)) }, [keyOf])
  const key = active && token && action ? keyOf(action) : null
  const [answer, setAnswer] = useState<{ key: string; state: State } | null>(null)
  const current = useRef<Lookup | null>(null)
  const settle = useRef(onApplied)
  useEffect(() => { settle.current = onApplied })

  useEffect(() => {
    if (!key || !token || !action || key === completed) return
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
        const { receipt } = await port.actionRead({ session_id: session, action_id: action }, token)
        if (!here()) return
        if (receipt.action_id !== action || receipt.method_version !== 1 ||
          (receipt.method !== PROMPT_METHOD && receipt.method !== 'agent.prompt.queue')) throw new Error('Invalid prompt receipt')
        receiptReads.note(receipt)
        if (receipt.state === 'applied') {
          finish()
          settle.current(action)
        } else if (applied) {
          // A completed prompt gets one cleanup attempt on each new opening.
          finish()
        } else if (receipt.state === 'refused' || receipt.state === 'rejected') {
          finish()
          await uploads.reconcile(session)
        } else if (receipt.state === 'unknown') {
          setAnswer({ key, state: 'unknown' })
          return { kind: 'quote', quote: receipt.method === PROMPT_METHOD
            ? { action_id: action, revision: receipt.revision } : null }
        } else setAnswer({ key, state: 'pending' })
      } catch {
        if (!here()) return
        if (applied) finish()
        else setAnswer({ key, state: 'failed' })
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
  }, [account, action, applied, completed, key, openings, port, receiptReads, remember, session, token, uploads])

  const state = answer?.key === key ? answer.state : null
  const held = key !== null && completed !== key
  return {
    remember, held,
    canRelease: held && state === 'unknown',
    warning: !held ? null : state === null ? 'Checking the saved files.' : state === 'pending'
      ? 'The host is still processing the earlier prompt.'
      : 'The earlier prompt is unconfirmed. Sending again could run it twice.',
    check: () => { if (current.current?.key === key) current.current.check() },
    confirm: () => current.current?.key === key ? current.current.confirm() : Promise.resolve(undefined)
  }
}
