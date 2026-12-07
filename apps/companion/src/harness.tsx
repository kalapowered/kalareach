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
  }
}

const root = document.getElementById('root')
if (!root) throw new Error('The application has no root element.')

// Before the shell reads what the page kept: a reset the strip asked for is done here.
applyPendingReset(window.localStorage, window.sessionStorage)

// The device's drafts are kept in the page's storage, which is what lets a reload stand for the
// application being started again.
const { port, controls } = fakeHost({
  drafts: new FakeDraftStore(window.localStorage),
  channelMessages: new FakeChannelMessageStore(window.localStorage)
})
window.krTestHost = controls

// `?sessions=` lengthens the host's list past a screen, for a test of what a scrolled list asks.
const longer = Number(new URLSearchParams(window.location.search).get('sessions'))
if (Number.isInteger(longer) && longer > 0) controls.addSessions(longer)

// Where the web view has the person's text size to give, before the first render.
followTheSystemTextSize()

// `?holds` shows the page of the cases for two surfaces that hold one part, in place of the application.
createRoot(root).render(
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
