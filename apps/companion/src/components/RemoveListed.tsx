/**
 * Remove, for a computer the account lists.
 *
 * Remove takes the computer off the account's list and nothing else: its pairings and sessions go
 * on, so the question says so, and it is asked once. The question opens with the safe answer in
 * focus, and focus comes back to Remove when it closes, with an answer or without one. While a
 * remove is out the button stays where it is and says it is busy, because a button that is disabled
 * loses the focus a keyboard or a screen reader is on. A remove that did not go has the list read
 * again; if the row is still on it, the line under the button says it was not removed, and a row
 * that is gone or a list that cannot be read has no such line.
 */

import { useEffect, useRef, useState, type ReactNode } from 'react'

import { LISTED_REMOVE_FAILED, LISTED_REMOVE_QUESTION, type ListedComputer } from '../model/account'
import type { ListedHandle } from './useListedComputers'
import { Button } from './ui'

/** Remove, and the question it asks, for `computer`. */
export function RemoveListed({
  computer,
  listed,
  device,
  target,
  onGone
}: {
  readonly computer: ListedComputer
  readonly listed: ListedHandle
  readonly device: 'phone' | 'computer'
  /** The smallest a control may be on a touch screen, where there is one. */
  readonly target?: number
  /** Called when the row is gone, for the screen to put the focus where the person is. */
  readonly onGone?: () => void
}): ReactNode {
  const [asking, setAsking] = useState(false)
  const keep = useRef<HTMLButtonElement>(null)
  const remove = useRef<HTMLButtonElement>(null)
  const restore = useRef(false)
  const removing = listed.removals.get(computer.reference) === 'removing'
  const failed = listed.removals.get(computer.reference) === 'failed'
  const size = target === undefined ? undefined : { minBlockSize: target }
  const phone = device === 'phone'

  // Focus follows the question: to the safe answer when it opens, and back to Remove when it closes.
  useEffect(() => {
    if (asking) {
      keep.current?.focus()
      return
    }
    if (restore.current) {
      restore.current = false
      remove.current?.focus()
    }
  }, [asking])

  if (asking) {
    return (
      <div
        className={phone ? 'pl-ask' : 'paired-host-ask'}
        role="group"
        aria-label="Remove"
        data-testid="remove-listed-ask"
      >
        <p className={phone ? 'pl-fact' : 'small'}>{LISTED_REMOVE_QUESTION}</p>
        <div className={phone ? 'pl-ask-buttons' : 'row wrap'}>
          <Button
            ref={keep}
            data-testid="keep-listed"
            style={size}
            onClick={() => {
              restore.current = true
              setAsking(false)
            }}
          >
            Keep it
          </Button>
          <Button
            tone="danger"
            data-testid="remove-listed-confirm"
            style={size}
            onClick={() => {
              restore.current = true
              setAsking(false)
              void listed.remove(computer.reference).then((gone) => {
                if (gone) onGone?.()
              })
            }}
          >
            Remove
          </Button>
        </div>
      </div>
    )
  }
  return (
    <>
      <Button
        ref={remove}
        tone="quiet"
        data-testid="remove-listed"
        aria-label={`Remove ${computer.platform}`}
        aria-disabled={removing}
        style={size}
        onClick={() => {
          if (removing) return
          setAsking(true)
        }}
      >
        Remove
      </Button>
      {failed ? (
        <p
          role="alert"
          className={`remove-listed-failure danger-text ${phone ? 'pl-fact' : 'small'}`}
          data-testid="remove-listed-failure"
        >
          {LISTED_REMOVE_FAILED}
        </p>
      ) : null}
    </>
  )
}
