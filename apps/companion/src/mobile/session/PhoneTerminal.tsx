/**
 * The phone's terminal: the session's screen as cells drawn as text, zoomed by a pinch, moved by a
 * one-finger drag in view mode and, with control, turning the program's wheel by a one-finger drag
 * (or moving the window by it while the program reports no mouse).
 * The grid's own cell is measured from a probe of its font, so the page can tell the host how many
 * cells the surface shows.
 */

import { useId, useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode } from 'react'
import { flushSync } from 'react-dom'

import type { PaletteState } from '@kalareach/protocol'

import type { TerminalRoom, TerminalScreen, TerminalWheel } from '../../host/port'
import { stretchesOf, styleOf } from '../../terminal/cells'
import { cursorColourOf, placedCursor, selectionRule, type PlacedCursor } from '../../terminal/frame'
import { cellUnder, dragRows, heldTurns, type TerminalCell } from '../../terminal/input'
import { Button } from '../../components/ui'
import { LIVE, LIVE_NAME, ZOOM_STEPS, type ViewMode } from '../../terminal/modes'
import {
  beginDrag,
  dragTo,
  releaseDrag,
  restartDrag,
  type Cells,
  type CellSize,
  type HeldDrag,
  type Point
} from '../../terminal/pan'

/** The zoom step nearest `scale`. */
function nearestZoom(scale: number): number {
  let nearest = 0
  ZOOM_STEPS.forEach((step, index) => {
    if (Math.abs(step - scale) < Math.abs((ZOOM_STEPS[nearest] ?? step) - scale)) nearest = index
  })
  return nearest
}

/** How many cells the probe that measures the grid's cell holds. */
const PROBE_CELLS = 10

/** One cell of the phone's grid in pixels: a column of the probe, and a line of the grid. */
export function cellOf(probe: HTMLSpanElement | null): CellSize | null {
  const box = probe?.getBoundingClientRect()
  if (!probe || !box || box.width <= 0) return null
  const grid = probe.parentElement
  const style = grid ? getComputedStyle(grid) : null
  const line = style?.lineHeight ?? ''
  const size = parseFloat(style?.fontSize ?? '')
  // A line is as tall as the grid's own line height, which a unitless one gives as a multiple.
  const pitch = line.endsWith('px')
    ? parseFloat(line)
    : Number.isFinite(parseFloat(line)) && Number.isFinite(size)
      ? parseFloat(line) * size
      : box.height
  return { width: box.width / PROBE_CELLS, height: pitch > 0 ? pitch : box.height }
}

/** The screen where it rests. */
const AT_REST: Point = { x: 0, y: 0 }

/** How far, in pixels, a finger may move and still have tapped. */
const TAP_REACH = 10

/**
 * The session's cursor in its steady shape, over the cell it is in. It is placed against the grid, so
 * the grid's own padding is where the first cell begins: at the sides the second gap, and over the
 * lines the padding that the session gives the grid (`--terminal-pad-block`, which a keyboard changes).
 */
function cursorStyle(cursor: PlacedCursor, cell: CellSize, palette: PaletteState): CSSProperties {
  const colour = cursorColourOf(palette)
  const edge =
    cursor.shape === 'underline'
      ? { borderBottom: `2px solid ${colour}` }
      : cursor.shape === 'bar'
        ? { borderLeft: `2px solid ${colour}` }
        : { border: `1px solid ${colour}` }
  return {
    position: 'absolute',
    left: `calc(var(--gap-2) + ${String(cursor.column * cell.width)}px)`,
    top: `calc(var(--terminal-pad-block) + ${String(cursor.line * cell.height)}px)`,
    width: cell.width,
    height: cell.height,
    boxSizing: 'border-box',
    pointerEvents: 'none',
    ...edge
  }
}

/**
 * The session's screen, as cells drawn as text, zoomed by the pinch and moved by a drag in view mode,
 * and in control mode over a program that reports no mouse.
 */
export function PhoneTerminal({
  screen,
  busy,
  ended,
  openingKey,
  shift,
  roomNow,
  onPan,
  surfaceRef,
  probeRef,
  mode,
  zoom,
  onZoom,
  controlling,
  programWheel,
  onProgramWheel,
  onTap,
  onPreventedTap,
  onLive
}: {
  readonly screen: TerminalScreen | null
  readonly busy: boolean
  readonly ended: boolean
  /** Which opening of which session the screen is, which a drag belongs to. */
  readonly openingKey: string
  /** Where the screen is drawn from its own place: moved by the moves not yet settled. */
  readonly shift: Cells
  readonly roomNow: () => TerminalRoom | null
  readonly onPan: (cells: Cells) => Cells
  readonly surfaceRef: React.RefObject<HTMLDivElement | null>
  readonly probeRef: React.RefObject<HTMLSpanElement | null>
  readonly mode: ViewMode
  readonly zoom: number
  readonly onZoom: (steps: number) => void
  /**
   * Whether the view controls the program, so a drag in control mode turns its wheel, or moves the
   * window while the program reports no mouse.
   */
  readonly controlling: boolean
  /** Whether a wheel turn reaches the program, or null with no screen. */
  readonly programWheel: TerminalWheel | null
  /** Turns the program's wheel `turns` times at the session's cell `at`. */
  readonly onProgramWheel: (at: TerminalCell, turns: number) => void
  /** A tap (a press and release within a few pixels) while the view controls the program: it shows or hides the keyboard. It sends nothing and asks for nothing, and moves no window. */
  readonly onTap: () => void
  readonly onPreventedTap: (pointerId: number) => void
  /**
   * Brings the window back to the live screen, or null where this control does not stand on the
   * screen: the window is not above the live screen, the view cannot move, or the tray holds it
   * beside the place words.
   */
  readonly onLive: (() => void) | null
}): ReactNode {
  // The fingers down in the gesture in progress, each where it is now. An event of any other finger
  // belongs to no gesture and is ignored.
  const pointers = useRef(new Map<number, Point>())
  // Where the gesture began. A drag is the displacement from that origin, not a sum of each move's
  // step: adding steps makes the distance depend on how many events the device sent.
  const start = useRef<{ x: number; y: number; spread: number } | null>(null)
  // The one-finger drag in progress that moves the window: in view mode, and in control mode over a
  // program that reports no mouse. The part of it not sent is drawn on a layer of its own, which only
  // the drag and the changes below touch.
  const dragging = useRef<HeldDrag | null>(null)
  const dragLayer = useRef<HTMLDivElement | null>(null)
  // The one-finger drag in control mode, which turns the program's wheel: its finger, where it began
  // counting rows from, the rows it has counted, and where the finger is.
  const turning = useRef<{ pointer: number; origin: number; counted: number; last: Point } | null>(null)
  // The pinch in progress: the zoom step it began at and how far apart the fingers were. While it
  // lasts the screen is scaled with the fingers, and the zoom takes the step nearest where they end.
  const pinching = useRef<{ zoom: number; spread: number } | null>(null)
  // The one finger that may still be a tap: where it went down. A second finger or a move past the
  // tap's reach ends the chance.
  const tapping = useRef<{ pointer: number; x: number; y: number } | null>(null)
  const touch = useRef<{ identifier: number; tapped: number | null } | null>(null)
  // One cell in pixels, measured once laid out at each zoom and screen, and again as the probe changes
  // size (a change of text size leaves the zoom and the screen as they were), for drawing the shift and
  // the cursor.
  const [cell, setCell] = useState<CellSize | null>(null)
  useLayoutEffect(() => {
    const probe = probeRef.current
    const measure = () => {
      const measured = cellOf(probe)
      setCell((current) =>
        current?.width === measured?.width && current?.height === measured?.height ? current : measured
      )
    }
    measure()
    if (probe === null || typeof ResizeObserver === 'undefined') return undefined
    const watching = new ResizeObserver(measure)
    watching.observe(probe)
    return () => {
      watching.disconnect()
    }
  }, [probeRef, zoom, screen])
  // The window moves with the finger in view mode, and in control mode while the program reports no
  // mouse: it has no wheel to turn, and the window's place never changes who holds the input.
  const draggable = (mode === 'view' || (controlling && programWheel === 'unreported')) && !ended

  // A history drag can start a browser fling even with touch-action: none.
  // After the first row moves, the original touch target can leave the grid.
  useLayoutEffect(() => {
    const surface = surfaceRef.current
    if (!surface || mode !== 'view' || ended) return
    let contact: AbortController | undefined
    const clear = () => {
      contact?.abort()
      contact = undefined
    }
    const pan = (event: TouchEvent) => {
      const held = dragging.current
      const finger = touch.current
      const target = event.target
      if (!event.cancelable || event.defaultPrevented || !held || !finger) return
      if (event.touches.length !== 1 || event.changedTouches.length !== 1 ||
          event.changedTouches[0]?.identifier !== finger.identifier) return
      if (!(target instanceof HTMLElement) || target.closest('button')) return
      // Only the first touchmove may be cancelable. Claim a drag toward history
      // before it crosses a row and keep that contact if the person reverses it.
      if (!contact && held.drag.sent.down >= 0) {
        const { origin } = held.drag
        if (held.last.y - origin.y <= Math.abs(held.last.x - origin.x) || !roomNow()?.up) return
      }
      event.preventDefault()
      if (contact) return
      contact = new AbortController()
      const { signal } = contact
      if (target !== surface) target.addEventListener('touchmove', pan, { passive: false, signal })
      target.addEventListener('touchend', clear, { passive: true, signal })
      target.addEventListener('touchcancel', clear, { passive: true, signal })
    }
    surface.addEventListener('touchstart', clear, { passive: true })
    surface.addEventListener('touchmove', pan, { passive: false })
    return () => {
      clear()
      surface.removeEventListener('touchstart', clear)
      surface.removeEventListener('touchmove', pan)
    }
  }, [surfaceRef, mode, ended, openingKey, roomNow])

  /** Draws the part of the drag not sent. */
  const drawDrag = (at: Point) => {
    const layer = dragLayer.current
    if (layer === null) return
    layer.style.transform = at.x === 0 && at.y === 0 ? '' : `translate(${at.x}px, ${at.y}px)`
  }

  /**
   * Scales the screen with the fingers while a pinch lasts, from the point between them, so the
   * text grows and shrinks as they move and follows them back if they reverse. Nothing is sent:
   * the zoom changes once, when the pinch ends.
   */
  const drawPinch = (factor: number, around: Point | null) => {
    const layer = dragLayer.current
    const surface = surfaceRef.current
    if (layer === null) return
    if (factor === 1 || around === null || surface === null) {
      layer.style.transform = ''
      layer.style.transformOrigin = ''
      return
    }
    // The point between the fingers, in the layer's own box as it is laid out. The layer's drawn
    // box already carries the scale of the fingers' last movement, and an origin taken from it
    // would move with every movement and carry the text away from under them.
    const frame = surface.getBoundingClientRect()
    const left = frame.left + surface.clientLeft + layer.offsetLeft - surface.scrollLeft
    const top = frame.top + surface.clientTop + layer.offsetTop - surface.scrollTop
    layer.style.transformOrigin = `${around.x - left}px ${around.y - top}px`
    layer.style.transform = `scale(${factor})`
  }

  /** The scale the fingers have reached, as a factor of the zoom the pinch began at. */
  const pinchFactor = (held: { zoom: number; spread: number }): number => {
    const [first, second] = [...pointers.current.values()]
    if (first === undefined || second === undefined || held.spread === 0) return 1
    const spread = Math.hypot(first.x - second.x, first.y - second.y)
    const from = ZOOM_STEPS[held.zoom] ?? 1
    const lowest = ZOOM_STEPS[0]
    const highest = ZOOM_STEPS[ZOOM_STEPS.length - 1] ?? from
    const reached = Math.min(highest, Math.max(lowest, (from * spread) / held.spread))
    return reached / from
  }

  /** Ends the drag in progress, sending nothing: its part not sent is dropped. */
  const dropDrag = () => {
    dragging.current = null
    drawDrag(AT_REST)
  }

  /**
   * Sends the whole cells a drag has crossed, and draws the screen at its new place before the next
   * paint, so the screen and the drag's part on its own layer never show out of step. Drawing it may
   * draw a change of the view that was waiting, whose effects end or begin again the drag, so a
   * handler calls this last, once the drag and its part are stored.
   */
  const sendDragged = (cells: Cells) => {
    if (cells.across === 0 && cells.down === 0) return
    flushSync(() => {
      onPan(cells)
    })
  }

  // Every change of the view a gesture was made in ends it here, at the change itself: another
  // opening, another mode, or the view's end. A change that comes back to where it was is a change
  // too. The fingers still down leave the gesture, so what they do until they lift neither moves
  // the window nor reaches the program.
  useLayoutEffect(() => {
    pointers.current.clear()
    touch.current = null
    start.current = null
    dragging.current = null
    turning.current = null
    pinching.current = null
    const layer = dragLayer.current
    if (layer !== null) {
      layer.style.transform = ''
      layer.style.transformOrigin = ''
    }
  }, [openingKey, mode, ended, draggable])
  // A new cell size: a drag begins again from where the finger is, and its part not sent is dropped.
  const cellWidth = cell?.width
  const cellHeight = cell?.height
  useLayoutEffect(() => {
    const held = dragging.current
    if (held !== null) {
      dragging.current =
        cellWidth === undefined || cellHeight === undefined
          ? null
          : restartDrag(held, { width: cellWidth, height: cellHeight })
    }
    const layer = dragLayer.current
    if (layer !== null) layer.style.transform = ''
  }, [cellWidth, cellHeight])
  // A new cell size, or the program starting or stopping to read the wheel: a drag turning its wheel
  // counts again from where the finger is, and the part of a row it had is dropped.
  useLayoutEffect(() => {
    const held = turning.current
    if (held !== null) turning.current = { ...held, origin: held.last.y, counted: 0 }
  }, [cellWidth, cellHeight, programWheel])

  /** Takes the gesture's origin again from the fingers that are still down. */
  const rebase = () => {
    const points = [...pointers.current.values()]
    const first = points[0]
    if (!first) {
      start.current = null
      return
    }
    start.current = {
      x: first.x,
      y: first.y,
      spread:
        points.length >= 2 && points[1]
          ? Math.hypot(first.x - points[1].x, first.y - points[1].y)
          : 0
    }
  }

  /** A finger the browser took away: it ends what it was doing and sends nothing. */
  const forget = (pointer: number) => {
    if (!pointers.current.delete(pointer)) return
    if (tapping.current?.pointer === pointer) tapping.current = null
    rebase()
    if (dragging.current?.pointer === pointer) dropDrag()
    if (turning.current?.pointer === pointer) turning.current = null
    if (pinching.current !== null && pointers.current.size < 2) {
      // A pinch the browser ended changes nothing.
      pinching.current = null
      drawPinch(1, null)
    }
  }

  const palette = screen?.palette
  const cursor = screen === null ? null : placedCursor(screen)
  const gridName = useId()
  return (
    <div
      className="m-terminal"
      ref={surfaceRef}
      data-mode={mode}
      data-zoomed={!ended && (ZOOM_STEPS[zoom] ?? 1) > 1 ? '' : undefined}
      data-testid="mobile-terminal"
      aria-busy={busy}
      style={
        {
          '--zoom': ZOOM_STEPS[zoom] ?? 1,
          ...(palette
            ? {
                background: `rgb(${palette.background.red}, ${palette.background.green}, ${palette.background.blue})`
              }
            : {}),
          // In view mode the text is not selectable, so a press or a long press starts no selection.
          ...(mode === 'view' ? { userSelect: 'none', WebkitUserSelect: 'none' } : {})
        } as React.CSSProperties
      }
      onPointerDown={(event) => {
        // In view mode the press is the view's: the browser neither starts a selection nor drags
        // away text selected before, which would take the pointer from the drag.
        if (mode === 'view') event.preventDefault()
        event.currentTarget.setPointerCapture(event.pointerId)
        pointers.current.set(event.pointerId, { x: event.clientX, y: event.clientY })
        rebase()
        tapping.current =
          pointers.current.size === 1 ? { pointer: event.pointerId, x: event.clientX, y: event.clientY } : null
        // One finger drags the window in view mode, and in control mode over a program that reports no
        // mouse; in control mode otherwise it turns the program's wheel. A second finger ends either
        // and pinches.
        const at = { x: event.clientX, y: event.clientY }
        if (pointers.current.size === 1 && draggable && cell !== null) {
          dragging.current = { pointer: event.pointerId, drag: beginDrag(at), cell, last: at }
        } else if (pointers.current.size === 1 && mode === 'control' && controlling) {
          turning.current = { pointer: event.pointerId, origin: at.y, counted: 0, last: at }
        } else {
          if (dragging.current !== null) dropDrag()
          turning.current = null
          if (pointers.current.size === 2) {
            pinching.current = { zoom, spread: start.current?.spread ?? 0 }
          }
        }
      }}
      onPointerMove={(event) => {
        if (!pointers.current.has(event.pointerId)) return
        pointers.current.set(event.pointerId, { x: event.clientX, y: event.clientY })
        const maybe = tapping.current
        if (maybe !== null && Math.hypot(event.clientX - maybe.x, event.clientY - maybe.y) > TAP_REACH) {
          tapping.current = null
        }
        const pinch = pinching.current
        if (pinch !== null) {
          const [first, second] = [...pointers.current.values()]
          drawPinch(
            pinchFactor(pinch),
            first !== undefined && second !== undefined
              ? { x: (first.x + second.x) / 2, y: (first.y + second.y) / 2 }
              : null
          )
          return
        }
        const turned = turning.current
        if (turned !== null && turned.pointer === event.pointerId) {
          // A turn for each row the finger has crossed since the last, sent at the session's cell
          // under the finger now. Rows it crosses where no cell of the live screen is are dropped.
          const at = { x: event.clientX, y: event.clientY }
          const rows = cell === null ? turned.counted : dragRows(turned.origin, at.y, cell.height)
          turning.current = { ...turned, counted: rows, last: at }
          const turns = heldTurns(rows - turned.counted)
          const surface = surfaceRef.current
          const grid = probeRef.current?.parentElement
          if (turns === 0 || programWheel !== 'reaches' || screen === null || cell === null) return
          if (surface == null || grid == null) return
          const under = cellUnder(at, grid, surface, screen, cell)
          if (under !== null) onProgramWheel(under, turns)
          return
        }
        const held = dragging.current
        if (held === null || held.pointer !== event.pointerId) return
        // In control mode a touch that is still a tap moves no window: the drag counts from where it
        // began, so the cells it crossed go once it has left the tap's reach.
        if (mode === 'control' && tapping.current?.pointer === event.pointerId) return
        const room = roomNow()
        if (room === null) return
        const at = { x: event.clientX, y: event.clientY }
        const element = event.currentTarget
        const step = dragTo(held.drag, at, held.cell, room, {
          width: element.clientWidth,
          height: element.clientHeight
        })
        dragging.current = { ...held, drag: step.drag, last: at }
        drawDrag(step.offset)
        sendDragged(step.send)
      }}
      onTouchStart={(event) => {
        const finger = event.touches[0]
        touch.current = event.touches.length === 1 && finger ? { identifier: finger.identifier, tapped: null } : null
      }}
      onTouchCancel={() => { touch.current = null }}
      onTouchEnd={(event) => {
        // Opening the keyboard can move another control under the tap before WebKit sends
        // mousedown and click. Cancel those events at the finger that toggled the keyboard.
        const finger = touch.current
        touch.current = null
        if (finger && finger.tapped !== null && event.touches.length === 0 && event.changedTouches.length === 1 &&
            event.changedTouches[0]?.identifier === finger.identifier) {
          event.preventDefault()
          if (event.nativeEvent.defaultPrevented) onPreventedTap(finger.tapped)
        }
      }}
      onMouseDown={(event) => {
        // A touch's tap sends its `mousedown` after the `pointerup` that toggled the program's keyboard: left
        // alone, it moves the focus to the pane and lowers the keyboard again. The tap is the view's, as
        // the press on 'More keys and options' is.
        if (mode === 'control' && controlling) event.preventDefault()
      }}
      onPointerUp={(event) => {
        if (!pointers.current.has(event.pointerId)) return
        const pinch = pinching.current
        // A pinch ends on the zoom step nearest where the fingers left the text.
        const target = pinch === null ? null : nearestZoom((ZOOM_STEPS[pinch.zoom] ?? 1) * pinchFactor(pinch))
        pointers.current.delete(event.pointerId)
        // A finger leaving changes what the gesture is measured from, so the origin is taken
        // again from the fingers still down. Keeping the old one makes the next gesture jump by
        // whatever the lifted finger had travelled.
        rebase()
        // A tap with control shows or hides the program's keyboard; without control it does nothing.
        const wasTap = tapping.current?.pointer === event.pointerId
        tapping.current = null
        if (wasTap && mode === 'control' && controlling) {
          if (event.pointerType === 'touch' && touch.current) touch.current.tapped = event.pointerId
          onTap()
        }
        const held = dragging.current
        if (held?.pointer === event.pointerId) {
          // A lifted finger sends only the cells rounding adds.
          dropDrag()
          // A tap in control mode is the program's keyboard's alone: it moves no window.
          if (wasTap && mode === 'control') return
          const room = roomNow()
          if (room === null) return
          sendDragged(releaseDrag(held.drag, { x: event.clientX, y: event.clientY }, held.cell, room))
          return
        }
        // A finger turning the program's wheel sends nothing more as it lifts: a part of a row is no
        // turn, so a tap sends nothing.
        if (turning.current?.pointer === event.pointerId) turning.current = null
        if (pinch !== null) {
          pinching.current = null
          drawPinch(1, null)
          // The nearest step decides, which is also what keeps an unsteady two-finger touch from
          // changing anything: it ends nearer the step it began at than any other.
          if (target !== null && target !== pinch.zoom) onZoom(target - pinch.zoom)
        }
      }}
      onPointerCancel={(event) => {
        forget(event.pointerId)
      }}
      onDragStart={(event) => {
        if (mode === 'view') event.preventDefault()
      }}
      onLostPointerCapture={(event) => {
        forget(event.pointerId)
      }}
    >
      <div ref={dragLayer}>
        <pre
          className="m-terminal-grid"
          data-terminal-grid={gridName}
          style={{
            transform: `translate(${-shift.across * (cell?.width ?? 0)}px, ${
              -shift.down * (cell?.height ?? 0)
            }px)`
          }}
        >
          <span
            ref={probeRef}
            aria-hidden="true"
            style={{ position: 'absolute', visibility: 'hidden', pointerEvents: 'none' }}
          >
            {'M'.repeat(PROBE_CELLS)}
          </span>
          {/* Selected text takes the session's selection colours, as it does on the desktop. */}
          {palette ? <style data-terminal-selection="">{selectionRule(gridName, palette)}</style> : null}
          {screen && palette
            ? screen.lines.map((line, index) => (
                <span key={`${index}-${line.row}`} data-testid="mobile-terminal-line">
                  {stretchesOf(line).map((stretch) =>
                    stretch.piece === null ? (
                      <span key={stretch.column}>{stretch.text}</span>
                    ) : (
                      // A box of exactly the piece's cells that cuts what it holds at its edges, so
                      // no glyph, an italic one's overhang included, reaches the cells beside it.
                      <span
                        key={stretch.column}
                        data-cells={stretch.piece.cells}
                        style={{
                          ...styleOf(stretch.piece.rendition, palette),
                          display: 'inline-block',
                          width: `${stretch.text.length}ch`,
                          overflow: 'hidden',
                          verticalAlign: 'top'
                        }}
                      >
                        {stretch.text}
                      </span>
                    )
                  )}
                  {'\n'}
                </span>
              ))
            : null}
          {cursor === null || cell === null || !palette ? null : (
            <span
              aria-hidden="true"
              data-testid="terminal-cursor"
              data-line={cursor.line}
              data-column={cursor.column}
              data-shape={cursor.shape}
              style={cursorStyle(cursor, cell, palette)}
            />
          )}
        </pre>
      </div>
      {/* The way back, in the thumb's corner, while the window is above the live screen, the view can move and the
          tray is shut. The press is its own: no drag begins under it, and its mouse-down is cancelled, so it
          takes no focus and the program's field keeps it. It covers the last row's end only while the window is above.
          The layer round it is the terminal's own area, which the control is measured against: where the engine knows
          the container unit, as both engines that the build targets do, it never stands taller than the terminal does. */}
      {onLive === null ? null : (
        <div className="m-terminal-live-room">
          <span className="m-terminal-live">
            <Button
              data-testid="terminal-live"
              aria-label={LIVE_NAME}
              onPointerDown={(event) => {
                event.stopPropagation()
              }}
              onMouseDown={(event) => {
                event.preventDefault()
              }}
              onClick={onLive}
            >
              {LIVE}
            </Button>
          </span>
        </div>
      )}
    </div>
  )
}
