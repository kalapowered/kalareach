/**
 * The grid the phone's terminal asks the host for: as many cells as the surface shows at the current
 * zoom, a column measured from a probe of the grid's own font and a row as tall as the grid's own
 * lines. It is told to the host whenever the surface comes to be drawn, when the zoom changes, and as
 * the surface is resized (by the screen, the keyboard or the foot beneath it).
 */

import { useCallback, useEffect, useRef, type RefObject } from 'react'

import type { TerminalGrid } from '../../host/port'
import { FALLBACK_GRID } from '../../terminal/view'
import type { TerminalRoom } from './LaunchChips'
import { cellOf } from './PhoneTerminal'

/** What measures the grid: the surface, the probe inside its grid, the measure itself and the room it has. */
export interface GridMeasure {
  readonly surfaceRef: RefObject<HTMLDivElement | null>
  readonly probeRef: RefObject<HTMLSpanElement | null>
  readonly measure: () => TerminalGrid
  /**
   * The height the grid has now and what one row takes, both in pixels, for the row of agent starts to weigh
   * its place; null while they cannot be measured. The height is the surface's box as laid out, to the layout's
   * own fraction of a pixel (`clientHeight` is rounded), inside its border and the grid's padding.
   */
  readonly terminalRoom: () => TerminalRoom | null
}

/** The refs the phone's terminal is drawn against and the measure of the grid they give. */
export function useTerminalGrid(): GridMeasure {
  const surfaceRef = useRef<HTMLDivElement | null>(null)
  const probeRef = useRef<HTMLSpanElement | null>(null)
  const measure = useCallback((): TerminalGrid => {
    const surfaceElement = surfaceRef.current
    const grid = probeRef.current?.parentElement
    const cell = cellOf(probeRef.current)
    if (!surfaceElement || !grid || cell === null) return FALLBACK_GRID
    const style = getComputedStyle(grid)
    const across =
      surfaceElement.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)
    const down =
      surfaceElement.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom)
    const columns = Math.floor(across / cell.width)
    // A partial first row can still scroll. A zero-height grid still needs the fallback.
    const rows = down / cell.height
    return Number.isFinite(columns) && Number.isFinite(rows) && columns > 0 && rows > 0
      ? { columns, rows: Math.max(1, Math.floor(rows)) }
      : FALLBACK_GRID
  }, [])
  const terminalRoom = useCallback((): TerminalRoom | null => {
    const surfaceElement = surfaceRef.current
    const grid = probeRef.current?.parentElement
    const cell = cellOf(probeRef.current)
    if (!surfaceElement || !grid || cell === null) return null
    const frame = getComputedStyle(surfaceElement)
    const style = getComputedStyle(grid)
    const height =
      surfaceElement.getBoundingClientRect().height -
      parseFloat(frame.borderTopWidth) -
      parseFloat(frame.borderBottomWidth) -
      parseFloat(style.paddingTop) -
      parseFloat(style.paddingBottom)
    return Number.isFinite(height) ? { height, rowHeight: cell.height } : null
  }, [])
  return { surfaceRef, probeRef, measure, terminalRoom }
}

/**
 * Tells the host the grid while the surface is drawn, whatever the cause (a first drawing, an opening
 * that answers or is replaced), when the zoom changes, as the surface is resized, and as the text of the
 * grid changes size under a surface that stays as it was (the probe is the part that grows). The watch
 * goes when the surface does.
 */
export function useTellTerminalGrid(
  grid: GridMeasure,
  shown: boolean,
  zoom: number,
  resize: (grid: TerminalGrid) => void
): void {
  const { surfaceRef, probeRef, measure } = grid
  useEffect(() => {
    if (!shown) return
    resize(measure())
    const element = surfaceRef.current
    if (!element || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(() => {
      resize(measure())
    })
    observer.observe(element)
    if (probeRef.current) observer.observe(probeRef.current)
    return () => {
      observer.disconnect()
    }
  }, [shown, zoom, resize, measure, surfaceRef, probeRef])
}
