/**
 * Which shell this device gets.
 *
 * One bundle serves five platforms. The desktop window and the phone are two layouts of one
 * product, not two products, so the choice is made once, here, from what the platform says it is.
 * A build that is not on a phone never renders a line of the mobile shell.
 */

import { useInsertionEffect, type ReactNode } from 'react'

import { App } from '../App'
import { useApp } from '../app/state'
import { BackStackProvider } from '../components/back-stack'
import { PhoneBoundary } from './components/PhoneBoundary'
import { FirstRun } from './first-run/FirstRun'
import { PHONE_SHOWS } from './hidden-features'
import { MobileApp, type MobileBuild } from './MobileApp'
import { detectSurface, isMobileSurface, type MobilePlatform, type Surface } from './platform'
import { VoiceRoute } from '../voice/VoiceRoute'

/** Reads the surface from this device, with an override for a test that states one. */
export function surfaceOf(search?: string): Surface {
  const stated = search ? new URLSearchParams(search).get('surface') : null
  if (stated === 'ios' || stated === 'android' || stated === 'desktop') return stated
  return detectSurface(
    typeof navigator === 'undefined' ? '' : navigator.userAgent,
    typeof navigator === 'undefined' ? 0 : navigator.maxTouchPoints
  )
}

/** The phone's stack of open surfaces, fed by the platform's Back through the host port. */
function PhoneBack({ surface, children }: { readonly surface: MobilePlatform; readonly children: ReactNode }): ReactNode {
  const { port } = useApp()
  // The bars measure in their layout effects. Install the phone CSS before any
  // child measures, and keep it through the handover from pairing to the app.
  useInsertionEffect(() => {
    const root = document.documentElement
    const previous = root.dataset.surface
    root.dataset.surface = surface
    return () => {
      if (previous === undefined) delete root.dataset.surface
      else root.dataset.surface = previous
    }
  }, [surface])

  return <BackStackProvider source={port}>{children}</BackStackProvider>
}

/** The shell for a surface. */
export function Shell({
  surface,
  build,
  firstRun = true
}: {
  readonly surface: Surface
  readonly build?: MobileBuild
  /**
   * Whether a phone with no host paired shows the first launch before the application. The
   * shipped entry always does; a test page that opens the application on a scripted host with
   * nothing paired turns it off.
   */
  readonly firstRun?: boolean
}): ReactNode {
  const isVoice =
    typeof window !== 'undefined' &&
    (new URLSearchParams(window.location.search).get('tab') === 'voice' ||
      new URLSearchParams(window.location.search).get('view') === 'voice')
  if (!isMobileSurface(surface)) return isVoice ? <VoiceRoute surface={surface} /> : <App />
  // The phone's voice routes stand behind the constant that leaves the feature out of this build:
  // with it false both addresses open what the entry opens with no such word. They also stand behind
  // the first launch like the application: with no host paired there is nothing to talk to.
  const app = PHONE_SHOWS.voice && isVoice ? <VoiceRoute surface={surface} /> : <MobileApp surface={surface} build={build} />
  // Last, around all of it: what the bars themselves throw is caught here and not by the screen's own.
  // The stack of open surfaces that the platform's Back closes stands outside that boundary and above
  // the first launch, so that its pages and the application's surfaces answer one Back, and so that
  // the error screen, with nothing open on it, sends the application to the background on a Back.
  return (
    <PhoneBack surface={surface}>
      <PhoneBoundary form="app">{firstRun ? <FirstRun surface={surface}>{app}</FirstRun> : app}</PhoneBoundary>
    </PhoneBack>
  )
}
