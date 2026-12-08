/**
 * What the field showed at a press that takes the focus from it stays in the draft.
 *
 * The openers of the composer's sheets take the focus from the field, and a focus that leaves ends the
 * composition of an input method. The engines commit the marked text, and the field's change handler
 * writes it to the draft; one that drops it instead would take from the draft what the field showed. At
 * the press this records what the field showed; once the composition has ended (or a moment has
 * passed, where an engine says nothing), a field that holds what it held less the marked text is given
 * back the value it showed. A candidate that was not chosen yet is lost in either case: that is the
 * named limit of the rule. A field that holds the marked text, or the text the engine made of it, is
 * left as it is.
 *
 * What the field showed is the draft's only while the draft is still that text, or that text less the
 * marked text. The record ends, and nothing is put back, at the first of these: a press that commits a
 * prompt (the host's answer then empties the field, which would read as a drop); a draft whose text is
 * neither of the two (the person wrote on, or the host changed it); the end of the composition; the wait
 * for it; a change of session.
 */

import { useCallback, useEffect, useRef, type RefObject } from 'react'

/** How long an engine that says nothing of the end of a composition is waited for, in milliseconds. */
export const GUARD_WAIT_MS = 300

interface Shown {
  /** What the field showed at the press, the marked text in it. */
  readonly value: string
  /** What the field holds once the engine has dropped the marked text and changed nothing else. */
  readonly without: string
}

/**
 * Records the field's value at a press, and puts it back if the focus leaving dropped the marked text.
 * What it recorded belongs to `scope` (the session that shows the field): when the scope changes, the
 * record and the wait for the end of a composition are dropped, so a late check never writes one
 * session's text into another session's draft. `draftText` is the draft's text as the screen holds it.
 * `committed` is called by the press that sends the draft. The guard listens on the field element that
 * `field` holds after each drawing, so a field that is drawn again as a new element is listened to.
 */
export function useCompositionGuard(
  field: RefObject<HTMLTextAreaElement | null>,
  restore: (text: string) => void,
  scope: string,
  draftText: string
): { readonly pressed: () => void; readonly committed: () => void } {
  const marked = useRef<string | null>(null)
  const shown = useRef<Shown | null>(null)
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null)
  // Ends the record and the wait for the end of a composition: nothing is put back after it.
  const forget = useCallback(() => {
    shown.current = null
    if (timer.current !== null) clearTimeout(timer.current)
    timer.current = null
  }, [])
  useEffect(() => forget, [scope, forget])
  useEffect(() => {
    const was = shown.current
    if (was !== null && draftText !== was.value && draftText !== was.without) forget()
  }, [draftText, forget])
  // What the end of a composition, or the wait for one, does: kept in a ref so that the listeners and
  // the timer always run the latest.
  const check = useRef<() => void>(() => undefined)
  useEffect(() => {
    check.current = () => {
      if (timer.current !== null) clearTimeout(timer.current)
      timer.current = null
      const was = shown.current
      shown.current = null
      const area = field.current
      if (was === null || area === null) return
      // Dropped means just that: the field holds what it held, less the marked text. Text that the engine
      // committed, as it was marked or changed (a converted word, a correction), is the field's own.
      if (area.value === was.without) restore(was.value)
    }
  })

  // The field is a new element each time its view is drawn again (conversation, terminal view, conversation),
  // and the ref object stays the same: after every drawing the listeners are moved to the element that the ref
  // holds now. A new field has no composition under way, and a record of the old field's is not its own.
  const listening = useRef<{ readonly area: HTMLTextAreaElement; readonly detach: () => void } | null>(null)
  useEffect(() => {
    const area = field.current
    if (listening.current?.area === area) return
    listening.current?.detach()
    listening.current = null
    marked.current = null
    forget()
    if (area === null) return
    const start = () => {
      marked.current = ''
    }
    const update = (event: CompositionEvent) => {
      marked.current = event.data
    }
    const end = () => {
      marked.current = null
      // The field's value is final once the engine has finished with the event.
      if (shown.current !== null) setTimeout(() => {
        check.current()
      }, 0)
    }
    area.addEventListener('compositionstart', start)
    area.addEventListener('compositionupdate', update)
    area.addEventListener('compositionend', end)
    listening.current = {
      area,
      detach: () => {
        area.removeEventListener('compositionstart', start)
        area.removeEventListener('compositionupdate', update)
        area.removeEventListener('compositionend', end)
      }
    }
  })
  useEffect(
    () => () => {
      listening.current?.detach()
      listening.current = null
      forget()
    },
    [forget]
  )

  const pressed = () => {
    const area = field.current
    const text = marked.current
    if (area === null || text === null || text === '') return
    // The marked text ends at the caret; where it does not, its first place in the value is taken.
    const end = area.selectionStart
    const start = end - text.length
    const at = area.value.slice(start, end) === text ? start : area.value.indexOf(text)
    if (at < 0) return
    shown.current = { value: area.value, without: area.value.slice(0, at) + area.value.slice(at + text.length) }
    if (timer.current !== null) clearTimeout(timer.current)
    timer.current = setTimeout(() => {
      check.current()
    }, GUARD_WAIT_MS)
  }

  return { pressed, committed: forget }
}
