/**
 * The control strip of the test harness.
 *
 * A test driving the application on a device cannot reach into the page, so the few things a
 * browser test does through the scripted host's controls are buttons here: contact with the host
 * lost and regained, sends held and released, what the page keeps of drafts and sends cleared, and
 * the record of taps on a message's links started.
 * The harness bundle is built only for tests, so this never ships in a desktop or phone build.
 *
 * It is one small control in the corner until it is opened, and it closes after each choice, so it
 * is out of the way of the screen being tested and out of its measurements. It sits below the status
 * bar, which takes a tap in its own area for itself.
 */

import { useEffect, useState, type ReactNode } from 'react'

import { TapRecord, fillForTaps } from './harness-taps'
import type { FakeHostControls, HeldMutations } from './host/fake'
import { FAKE_CHANNEL_MESSAGES_KEY } from './host/fake-channel-messages'
import { FAKE_DRAFTS_KEY } from './host/fake-drafts'
import { SUBMISSIONS_KEY } from './mobile/model/store'

/** What tells the next page that a reset was asked for. */
const RESET_KEY = 'kr.harness.reset'

/**
 * Clears what the page keeps of drafts and sends, if the strip asked for it, before the page shows
 * anything.
 *
 * The page writes what it holds as it is unloaded, so clearing at the moment of the reset is undone
 * by the unload that follows it. The reset is asked for there and done here, by the page that
 * starts after, and once: a draft written later is kept.
 */
export function applyPendingReset(storage: Storage, session: Storage): void {
  if (session.getItem(RESET_KEY) === null) return
  session.removeItem(RESET_KEY)
  storage.removeItem(FAKE_DRAFTS_KEY)
  storage.removeItem(FAKE_CHANNEL_MESSAGES_KEY)
  storage.removeItem(SUBMISSIONS_KEY)
}

/** The strip, for the scripted host `controls` drives. */
export function HarnessStrip({
  controls,
  storage = window.localStorage,
  session = window.sessionStorage,
  reload = () => {
    window.location.reload()
  }
}: {
  readonly controls: FakeHostControls
  readonly storage?: Storage
  readonly session?: Storage
  readonly reload?: () => void
}): ReactNode {
  const [open, setOpen] = useState(false)
  const [held, setHeld] = useState<HeldMutations | null>(null)
  const [submissions, setSubmissions] = useState(controls.submissions)
  const [taps, setTaps] = useState(false)

  const choose = (action: () => void) => () => {
    action()
    setSubmissions(controls.submissions)
    setOpen(false)
  }

  return (
    <>
    <div
      id="kr-strip"
      style={{
        position: 'fixed',
        // Below the status bar, whose own area takes a tap for itself, and at the end of the line,
        // where no screen of the application puts a control.
        insetBlockStart: 'env(safe-area-inset-top, 0px)',
        insetInlineEnd: 0,
        zIndex: 2147483647,
        opacity: 0.45,
        display: 'flex',
        flexDirection: 'row-reverse',
        alignItems: 'flex-start'
      }}
    >
      <button
        type="button"
        aria-label="Controls"
        id="kr-strip-toggle"
        style={{ inlineSize: 22, blockSize: 22, padding: 0 }}
        onClick={() => {
          setSubmissions(controls.submissions)
          setOpen((now) => !now)
        }}
      >
        ·
      </button>
      {open ? (
        <div style={{ display: 'flex', flexWrap: 'wrap', justifyContent: 'flex-end', gap: 2, maxInlineSize: '90vw', background: 'Canvas', color: 'CanvasText' }}>
          <button type="button" id="kr-strip-lose" onClick={choose(() => { controls.setConnected(false) })}>
            Lose contact
          </button>
          <button type="button" id="kr-strip-restore" onClick={choose(() => { controls.setConnected(true) })}>
            Restore contact
          </button>
          <button
            type="button"
            id="kr-strip-hold"
            disabled={held !== null}
            onClick={choose(() => {
              setHeld(controls.holdMutation())
            })}
          >
            Hold sends
          </button>
          <button
            type="button"
            id="kr-strip-release"
            onClick={choose(() => {
              held?.release()
              setHeld(null)
            })}
          >
            Release sends
          </button>
          <button
            type="button"
            id="kr-strip-reset"
            onClick={choose(() => {
              // Cleared now, so that nothing reads it meanwhile, and again by the next page.
              storage.removeItem(FAKE_DRAFTS_KEY)
              storage.removeItem(FAKE_CHANNEL_MESSAGES_KEY)
              storage.removeItem(SUBMISSIONS_KEY)
              session.setItem(RESET_KEY, '1')
              reload()
            })}
          >
            Reset
          </button>
          <button
            type="button"
            id="kr-strip-taps"
            onClick={choose(() => {
              fillForTaps(controls)
              setTaps(true)
            })}
          >
            Link taps
          </button>
          <button
            type="button"
            id="kr-strip-short-taps"
            onClick={choose(() => {
              fillForTaps(controls, true)
              setTaps(true)
            })}
          >
            Short link taps
          </button>
          <span id="kr-strip-submissions" data-testid="strip-submissions" aria-label={`Sends received: ${submissions}`}>
            {submissions}
          </span>
        </div>
      ) : null}
    </div>
    {taps ? <TapRecord controls={controls} /> : null}
    </>
  )
}

/**
 * Puts the keyboard away when a finger lifts from anything that is not a control.
 *
 * With a software keyboard up, the system moves the page under it, and the strip, which sits at the
 * top of the page, moves out of reach until the keyboard is away. The product's own pages offer no
 * way to put it away short of scrolling, so the harness gives its tests one: a tap on text or on
 * empty space, as the system's own applications have. A drag, and anything while text is selected,
 * is left alone. A tap that the page claims, by leaving its `mousedown` with no default, moves no focus
 * in a browser, and moves none here: a touch sends that `mousedown` after the `pointerup`, so the
 * keyboard goes at the tap's `click`, where it is known whether the page claimed the tap. It goes before
 * the page's own click handlers run, as a browser moves focus at the press: a handler that gives a link
 * the focus for the tap keeps it. The listener stands on the window in the capture phase, which comes
 * before every listener of the document whatever the order in which they were added, as the page's own
 * handlers stand on the document.
 */
export function TapAwayPutsTheKeyboardAway(): ReactNode {
  useEffect(() => {
    let down: { x: number; y: number } | null = null
    // A tap that ended on text or on empty space, and whether the page claimed the press (a mouse sends its
    // `mousedown` before the `pointerup`, a touch after it).
    let away = false
    let claimed = false
    const remember = (event: Event) => {
      const at = event as PointerEvent
      down = { x: at.clientX, y: at.clientY }
      away = false
      claimed = false
    }
    const lifted = (event: Event) => {
      const at = event as PointerEvent
      const started = down
      down = null
      away = false
      // A drag is a selection or a scroll, not a tap, and a selection that is there is the person's.
      if (started !== null && Math.hypot(at.clientX - started.x, at.clientY - started.y) > 6) return
      if ((window.getSelection()?.toString() ?? '') !== '') return
      const target = event.target
      const control = target instanceof Element && target.closest('textarea, input, select, button, a, [contenteditable]')
      away = control === null || control === false
    }
    const finishTouch = (event: TouchEvent) => {
      // A cancelled touchend sends no click. The next click can belong to the keyboard.
      if (event.defaultPrevented) away = false
    }
    const pressed = (event: Event) => {
      claimed = event.defaultPrevented
    }
    const clicked = () => {
      const goes = away && !claimed
      away = false
      if (!goes) return
      const active = document.activeElement
      if (active instanceof HTMLElement && active !== document.body) active.blur()
    }
    document.addEventListener('pointerdown', remember)
    document.addEventListener('pointerup', lifted)
    document.addEventListener('mousedown', pressed)
    window.addEventListener('touchend', finishTouch)
    window.addEventListener('click', clicked, true)
    return () => {
      document.removeEventListener('pointerdown', remember)
      document.removeEventListener('pointerup', lifted)
      document.removeEventListener('mousedown', pressed)
      window.removeEventListener('touchend', finishTouch)
      window.removeEventListener('click', clicked, true)
    }
  }, [])
  return null
}
