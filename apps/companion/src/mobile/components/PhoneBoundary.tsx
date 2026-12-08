/**
 * What a phone screen that throws shows: a plain word and a way on, never an empty application.
 *
 * An error in a render or an effect takes the whole tree above it away, and a tree that holds no
 * boundary is the whole application: an empty screen with no word. The boundary stands at two places.
 * Around the content of the screen that is shown it leaves the bars and the settings control alive,
 * and offers to draw the screen anew. Around the whole phone application it catches what the bars
 * themselves threw, and offers to load the application's page again. An error is caught once, at the
 * nearer of the two.
 *
 * It commits nothing and answers nothing. What a screen held goes with the screen: its presses, its
 * sheets and its timers end when it is taken away, and drawing it anew makes a fresh one, which asks
 * the host again for what it shows. The answers that were sent stay locked in the port, so a fresh
 * sheet does not offer the same request twice. The fallback shows no text of the error, which can
 * hold what a session holds; the console gets the error's name, the component stack and the screen's key.
 */

import { Component, type ErrorInfo, type ReactNode } from 'react'

import { useAnnounced } from '../../components/announcements'
import { Button } from '../../components/ui'

const TITLE = 'This screen stopped working'
const SENTENCE = 'Your sessions keep running on the computer.'

/** The line the console gets, ahead of the screen's key and the component stack. */
export const BOUNDARY_LOG = 'A phone screen stopped working'

interface PhoneBoundaryProps {
  /** `place` stands around one screen's content; `app` stands around the whole phone application. */
  readonly form: 'place' | 'app'
  /**
   * Which screen is shown. A change of it clears a fault, so a move to another screen shows that
   * screen and not the word about the last one.
   */
  readonly placeKey?: string
  /** What the `app` form's button does; the page's own reload where none is given. */
  readonly reload?: () => void
  readonly children: ReactNode
}

interface PhoneBoundaryState {
  readonly failed: boolean
  /** The key that the state was last read against. */
  readonly seen: string | undefined
}

/** The boundary of the phone: a class, because the library has no hook for a boundary. */
export class PhoneBoundary extends Component<PhoneBoundaryProps, PhoneBoundaryState> {
  override state: PhoneBoundaryState = { failed: false, seen: this.props.placeKey }

  static getDerivedStateFromError(): Pick<PhoneBoundaryState, 'failed'> {
    return { failed: true }
  }

  static getDerivedStateFromProps(
    props: PhoneBoundaryProps,
    state: PhoneBoundaryState
  ): PhoneBoundaryState | null {
    return props.placeKey === state.seen ? null : { failed: false, seen: props.placeKey }
  }

  override componentDidCatch(error: unknown, info: ErrorInfo): void {
    // The error's text is left out: the library reports the error itself, and its words can hold
    // what a session holds. What this line adds is where it happened.
    console.error(BOUNDARY_LOG, {
      kind: error instanceof Error ? error.name : typeof error,
      place: this.props.placeKey ?? 'app',
      componentStack: info.componentStack
    })
  }

  override render(): ReactNode {
    if (!this.state.failed) return this.props.children
    if (this.props.form === 'app') {
      return (
        <Stopped
          form="app"
          label="Reload"
          onPress={
            this.props.reload ??
            (() => {
              window.location.reload()
            })
          }
        />
      )
    }
    return (
      <Stopped
        form="place"
        label="Try again"
        onPress={() => {
          this.setState({ failed: false })
        }}
      />
    )
  }
}

/**
 * The fallback. Its words go to a screen reader through the region of the nearest scope, as a
 * banner's do, and so are said once when it appears; it has no live region of its own.
 */
function Stopped({
  form,
  label,
  onPress
}: {
  readonly form: 'place' | 'app'
  readonly label: string
  readonly onPress: () => void
}): ReactNode {
  useAnnounced(`${TITLE}. ${SENTENCE}`)
  const Heading = form === 'app' ? 'h1' : 'h2'
  return (
    <div className="m-fault" data-form={form} data-testid="screen-fault">
      <Heading className="m-fault-title">{TITLE}</Heading>
      <p className="m-fault-text">{SENTENCE}</p>
      <Button tone="primary" size="large" onClick={onPress}>
        {label}
      </Button>
    </div>
  )
}
