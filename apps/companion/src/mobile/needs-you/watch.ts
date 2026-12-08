import { useEffect, useMemo, useRef, type RefObject } from 'react'

import { answerOf, ANSWER, neededBy, placeOf } from './press'
import type { Frame } from '../../components/resting'
import { hasLayout, samePlace } from './room'
import { ANSWERS_SETTLE_MS } from './settle'

/**
 * Each answer's own clock, and a watch of its place. While the sheet is open, the rectangles of what each
 * answer needs (the answer, the safety sentence, the other answer of its pair) are read at each frame; when
 * an edge of them moves by more than `SAME_PLACE`, that answer's clock starts again at that frame. A press counts only if it began a whole
 * `ANSWERS_SETTLE_MS` after the last frame in which its answer moved, so a press that is under way when the
 * movement starts is void, and a scroll of the request that leaves an answer and what it needs where they
 * are starts no clock. This is the first line of defence; the list of causes that `useSettling` keeps is
 * the second, for the changes that no frame can see (another request, a new shape of the answers, the end
 * of a lock). A page with no layout has no frames to read. While the sheet is shut (`open` is false) no
 * frame is asked for and none is pending; each opening starts the watch with no place stored.
 */
export function useAnswerWatch(
  host: RefObject<HTMLElement | null>,
  open: boolean
): {
  /** Whether a press on `answer` that began at `began` follows the last movement of its place by the settle time. */
  readonly quiet: (began: number, answer: string) => boolean
} {
  const movedAt = useRef(new Map<string, number>())
  useEffect(() => {
    const sheet = host.current?.closest<HTMLElement>('.sheet') ?? null
    if (!open || sheet === null || !hasLayout()) return
    // Where each answer's parts stood when it last moved: a drift of less than the tolerance a frame
    // adds up against this place, so a slow move is seen once it has gone far enough.
    const places = new Map<string, readonly Frame[]>()
    let frame = 0
    const look = (time: number) => {
      frame = requestAnimationFrame(look)
      const present = new Set<string>()
      for (const control of Array.from(sheet.querySelectorAll<HTMLElement>(ANSWER))) {
        const answer = answerOf(control)
        const place = placeOf(neededBy(control))
        present.add(answer)
        const was = places.get(answer)
        if (was !== undefined && samePlace(was, place)) continue
        if (was !== undefined) movedAt.current.set(answer, time)
        places.set(answer, place)
      }
      for (const answer of Array.from(places.keys())) if (!present.has(answer)) places.delete(answer)
    }
    frame = requestAnimationFrame(look)
    const moved = movedAt.current
    return () => {
      cancelAnimationFrame(frame)
      moved.clear()
    }
  }, [host, open])
  return useMemo(
    () => ({
      quiet: (began: number, answer: string) => began >= (movedAt.current.get(answer) ?? -Infinity) + ANSWERS_SETTLE_MS
    }),
    []
  )
}
