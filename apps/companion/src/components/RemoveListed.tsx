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

import { markNote } from '../mobile/places/model'
import { LISTED_REMOVE_FAILED, LISTED_REMOVE_QUESTION, type ListedComputer } from '../model/account'
import { BACK_LAYER, useBackItem } from './back-stack'
import type { ListedHandle } from './useListedComputers'
import { Button } from './ui'

/**
 * The first group of a listed computer's mark, where another of `rows` lists the same platform, so
 * that two rows of one platform are told apart; null where the platform is its own. It is the rule
 * a paired computer's card follows when another has its name.
 */
export function listedNote(row: ListedComputer, rows: readonly ListedComputer[]): string | null {
  const named = (each: ListedComputer): { readonly name: string; readonly mark: string } => ({
    name: each.platform,
    mark: each.mark
  })
  return markNote(named(row), rows.map(named))
}

/** What a row is called to a screen reader: its platform, and its note where the platform is shared. */
export function listedName(row: ListedComputer, note: string | null): string {
  return note === null ? row.platform : `${row.platform} ${note}`
}

/** Remove, and the question it asks, for `computer`. */
export function RemoveListed({
  computer,
  note = null,
  listed,
  device,
  target,
  onGone
}: {
  readonly computer: ListedComputer
  /** The note that tells this row from another of its platform, where there is one. */
  readonly note?: string | null
  readonly listed: ListedHandle
  readonly device: 'phone' | 'computer'
  /** The smallest a control may be on a touch screen, where there is one. */
  readonly target?: number
  /**
   * Called when the row is gone, for the screen to put the focus where the person is: after a remove
   * the service took, and after a fresh list took the row away while the focus stood in it.
   */
  readonly onGone?: () => void
}): ReactNode {
  const [asking, setAsking] = useState(false)
  const keep = useRef<HTMLButtonElement>(null)
  const remove = useRef<HTMLButtonElement>(null)
  const restore = useRef(false)
  // Set when a fresh list takes this row away while the focus stands in it: the row then leaves the
  // screen, and the focus goes where a removed row's goes.
  const away = useRef(false)
  const latestOnGone = useRef(onGone)
  useEffect(() => {
    latestOnGone.current = onGone
  })
  useEffect(
    () => () => {
      if (away.current) latestOnGone.current?.()
    },
    []
  )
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

  // Keeping it closes the question and nothing else: no remove is out while the question is open,
  // since the question closes as Remove is confirmed.
  const keepIt = (): void => {
    restore.current = true
    setAsking(false)
  }
  // The platform's Back answers the question as Keep it does. The desktop has no stack, so there it
  // stands in none.
  useBackItem(BACK_LAYER.page, asking, keepIt)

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
            onClick={keepIt}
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
              void listed
                .remove(computer.reference, () => {
                  // The fresh list took the row away, and it is still on the screen: where the focus
                  // stands in it is looked at now, and acted on once the row has left.
                  const row = (remove.current ?? keep.current)?.closest('li') ?? null
                  away.current = row !== null && row.contains(document.activeElement)
                })
                .then((gone) => {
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
        aria-label={`Remove ${listedName(computer, note)}`}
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
