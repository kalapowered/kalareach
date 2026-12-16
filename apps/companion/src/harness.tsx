/**
 * The test harness's entry.
 *
 * The same application, against a host that answers without a machine behind it. This entry is
 * built only when a test build asks for it, so the desktop bundle never carries it.
 */

// First, so the colour mode is on the document before anything paints.
import './theme-init'

import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'

import { AppProvider } from './app/state'
import { fakeHost, type FakeHostControls } from './host/fake'
import { FakeChannelMessageStore } from './host/fake-channel-messages'
import { FakeDraftStore } from './host/fake-drafts'
import type { HostPort } from './host/port'
// The same shell choice the shipped entry makes, with `?surface=` so a browser test can ask for
// the phone's one without pretending to be a phone.
import { Shell, surfaceOf } from './mobile/entry'
import { followTheSystemTextSize } from './mobile/text-size'
import { HoldsFixture } from './harness-holds'
import { HarnessStrip, TapAwayPutsTheKeyboardAway, applyPendingReset } from './harness-strip'
import './styles/tokens.css'
import './styles/base.css'
import './styles/components.css'
import './styles/views.css'

declare global {
  interface Window {
    /** What a browser test drives the host with. */
    krTestHost?: FakeHostControls
    krTestRestart?: (between: () => void) => void
    /** Present while `?break=sessions` or `?break=session` is on: `mend` lets the host answer as it should. */
    krTestBreak?: { readonly mend: () => void }
  }
}

/**
 * `?break=sessions` makes the sessions list answer with an entry that the screen cannot draw, and
 * `?break=session` makes a session's agents read answer with a pending request that its screen cannot
 * draw, so that the screen throws while it renders, until `window.krTestBreak.mend()` is called. It is
 * a fault of the data the host gives, which no code of the application is changed to produce.
 */
function breakable(port: HostPort, search: string): HostPort {
  const what = new URLSearchParams(search).get('break')
  if (what !== 'sessions' && what !== 'session') return port
  let broken = true
  window.krTestBreak = {
    mend: () => {
      broken = false
    }
  }
  const spoiled = what === 'sessions' ? 'sessionList' : 'sessionAgents'
  return new Proxy(port, {
    get(target, key) {
      const member: unknown = Reflect.get(target, key)
      if (key !== spoiled || typeof member !== 'function') return member
      return async (...args: unknown[]): Promise<unknown> => {
        const answer = (await Reflect.apply(member, target, args)) as object
        if (!broken) return answer
        return what === 'sessions' ? { ...answer, sessions: [null] } : { ...answer, resources: [null] }
      }
    }
  })
}

const root = document.getElementById('root')
if (!root) throw new Error('The application has no root element.')

// Before the shell reads what the page kept: a reset the strip asked for is done here.
applyPendingReset(window.localStorage, window.sessionStorage)

// The device's drafts are kept in the page's storage, which is what lets a reload stand for the
// application being started again.
const { port: hostPort, controls } = fakeHost({
  drafts: new FakeDraftStore(window.localStorage),
  channelMessages: new FakeChannelMessageStore(window.localStorage)
})
const port = breakable(hostPort, window.location.search)
window.krTestHost = controls

// `?sessions=` lengthens the host's list past a screen, for a test of what a scrolled list asks.
const longer = Number(new URLSearchParams(window.location.search).get('sessions'))
if (Number.isInteger(longer) && longer > 0) controls.addSessions(longer)

// Where the web view has the person's text size to give, before the first render.
followTheSystemTextSize()

// `?holds` shows the page of the cases for two surfaces that hold one part, in place of the application.
const phone = (
  <StrictMode>
    {new URLSearchParams(window.location.search).has('holds') ? (
      <HoldsFixture />
    ) : (
      <AppProvider port={port}>
        <Shell
          surface={surfaceOf(window.location.search)}
          firstRun={new URLSearchParams(window.location.search).get('first_run') === '1'}
        />
        <HarnessStrip controls={controls} />
        <TapAwayPutsTheKeyboardAway />
      </AppProvider>
    )}
  </StrictMode>
)
let app = createRoot(root)
app.render(phone)
// Keep the host alive while the old provider leaves and a fresh one reads device storage.
if (new URLSearchParams(window.location.search).has('restart-phone')) {
  window.krTestRestart = between => {
    app.unmount()
    between()
    app = createRoot(root)
    app.render(phone)
  }
}
