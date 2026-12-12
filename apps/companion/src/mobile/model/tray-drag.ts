/**
 * The tray's drag down: the tray follows the finger one to one, a pull up meets friction, and the
 * release decides by how fast the finger went or how far it took the tray. A second finger is
 * ignored while one drags.
 */

/** Pixels a millisecond: a finger faster than this closes the tray whatever the distance. */
export const FLICK_SPEED = 0.11

/** The share of the tray's height a drag closes it from, however slow. */
export const FAR_SHARE = 0.4

/** How long a stretch of the drag the release's speed is read from. */
const SPEED_WINDOW_MS = 100

/** Where the finger was, and when. */
export interface Sample {
  readonly y: number
  readonly t: number
}

/** The finger's speed at its end, down positive, from the newest samples within the last stretch. */
export function speedOf(samples: readonly Sample[]): number {
  const last = samples.at(-1)
  if (last === undefined) return 0
  const first = samples.find((sample) => last.t - sample.t <= SPEED_WINDOW_MS) ?? last
  const elapsed = last.t - first.t
  return elapsed <= 0 ? 0 : (last.y - first.y) / elapsed
}

/** How far the tray is drawn from its place: down as far as the finger, up as friction allows. */
export function dragOffset(start: number, y: number, height: number): number {
  const moved = y - start
  if (moved >= 0) return moved
  const over = -moved
  return -((over * height * 0.55) / (height + 0.55 * over))
}

/** Whether a release closes the tray. */
export function dismissByDrag({
  offset,
  height,
  speed
}: {
  readonly offset: number
  readonly height: number
  readonly speed: number
}): boolean {
  if (offset <= 0 || height <= 0) return false
  return speed > FLICK_SPEED || offset >= height * FAR_SHARE
}

/** Whether a pointer is not the one that drags: a second finger changes nothing. */
export function ignoresPointer(dragging: number | null, pointer: number): boolean {
  return dragging !== null && dragging !== pointer
}
