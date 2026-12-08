/**
 * The pane a phone's session screen opens on (KR-REQ-12.25).
 *
 * A route into a session can name the pane, so an approval that is answered in the terminal opens
 * the session there. A route that names none opens the terminal, which works for every session,
 * unless the session's agent is bound when the screen is first drawn. The pane never moves by
 * itself after that first drawing: what the host says of the session later changes the words of the
 * conversation, not the pane.
 */

import { afterEach, describe, expect, it } from 'vitest'
import { cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider, useSession } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import type { ReactNode } from 'react'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

afterEach(() => {
  cleanup()
})

function OnSession({
  initialPane,
  sessionId = SESSION_MAIN
}: {
  readonly initialPane?: 'semantic' | 'terminal'
  readonly sessionId?: string
}): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={sessionId}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
      initialPane={initialPane}
      onBack={() => undefined}
    />
  )
}

/** Says whether the session's conversation has been read into the window yet. */
function Read({ sessionId }: { readonly sessionId: string }): ReactNode {
  const { state } = useSession(sessionId)
  return <p data-testid="read">{state.agent.binding === null ? 'unread' : 'read'}</p>
}

/** The phone, opened on one session as a notification about it opens it: no pane is named. */
function openFromAddress(port: HostPort, sessionId: string): void {
  window.history.replaceState(null, '', `/?session=${sessionId}`)
  try {
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
  } finally {
    window.history.replaceState(null, '', '/')
  }
}

const paneShown = () => document.querySelector('[data-pane]')?.getAttribute('data-pane') ?? null

describe('the pane the phone session screen opens on', () => {
  it('opens_on_the_terminal_when_the_route_names_it', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <OnSession initialPane="terminal" />
      </AppProvider>
    )
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
  })

  it('keeps_the_conversation_when_the_route_names_it_and_no_agent_is_bound', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <OnSession initialPane="semantic" />
      </AppProvider>
    )
    await screen.findByTestId('mobile-conversation')
    expect(paneShown()).toBe('semantic')
  })

  it('changes_nothing_when_the_tab_of_the_pane_already_shown_is_tapped', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <OnSession initialPane="semantic" />
      </AppProvider>
    )
    await screen.findByTestId('mobile-conversation')
    await person.click(screen.getByRole('tab', { name: 'Conversation' }))
    expect(paneShown()).toBe('semantic')
    expect(screen.getByTestId('mobile-conversation')).toBeInTheDocument()
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    expect(paneShown()).toBe('terminal')
    expect(screen.queryByTestId('mobile-conversation')).toBeNull()
  })

  it('opens_on_the_terminal_when_the_route_names_none_and_no_agent_is_bound', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <Read sessionId={SESSION_MAIN} />
        <OnSession />
      </AppProvider>
    )
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
    expect(screen.queryByTestId('mobile-conversation')).toBeNull()
  })

  it('opens_on_the_conversation_when_the_route_names_none_and_the_agent_is_bound_at_the_first_drawing', async () => {
    const { port } = fakeHost()
    const visit = (stage: 'first' | 'away' | 'again'): ReactNode => (
      <AppProvider port={port}>
        <Read sessionId={SESSION_MAIN} />
        {stage === 'away' ? null : <OnSession key={stage} />}
      </AppProvider>
    )
    const { rerender } = render(visit('first'))
    // The first visit reads the agent after it is drawn: the binding arrives later, and the pane,
    // which the first drawing chose, does not move for it.
    await waitFor(() => {
      expect(screen.getByTestId('read')).toHaveTextContent('read')
    })
    expect(paneShown()).toBe('terminal')
    // The person comes back to the session: the window holds the binding now.
    rerender(visit('away'))
    rerender(visit('again'))
    await screen.findByTestId('mobile-conversation')
    expect(paneShown()).toBe('semantic')
  })

  it('keeps_a_pane_the_route_names_when_the_agent_is_bound_at_the_first_drawing', async () => {
    const { port } = fakeHost()
    const visit = (stage: 'first' | 'away' | 'again'): ReactNode => (
      <AppProvider port={port}>
        <Read sessionId={SESSION_MAIN} />
        {stage === 'away' ? null : <OnSession key={stage} initialPane={stage === 'again' ? 'terminal' : undefined} />}
      </AppProvider>
    )
    const { rerender } = render(visit('first'))
    await waitFor(() => {
      expect(screen.getByTestId('read')).toHaveTextContent('read')
    })
    rerender(visit('away'))
    rerender(visit('again'))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
  })
})

describe('the words of a session with no agent bound, opened from an address', () => {
  const REASON = 'Messages from the phone do not reach this session. Use the Terminal tab.'
  const PANE = 'No conversation to show for this session. Use the Terminal tab.'
  const GONE = [
    'No agent is running in this session.',
    'Nothing in this conversation yet.',
    'Messages from the phone do not reach this agent.',
    'The phone does not show this agent’s conversation.'
  ]

  /** A session of the host's list that holds no agent's conversation, opened from its address. */
  async function openedOnTheConversation(
    session: (port: HostPort, controls: FakeHostControls) => Promise<string> | string
  ): Promise<void> {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    openFromAddress(port, await session(port, controls))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
    await person.click(screen.getByRole('tab', { name: 'Conversation' }))
  }

  /** The id of a plain shell session that the host lists, in which no agent is known. */
  async function aShell(port: HostPort, controls: FakeHostControls): Promise<string> {
    controls.addSessions(1)
    const listed = await port.sessionList({ environment_id: null, include_closed: false })
    return listed.sessions.at(-1)?.session_id ?? ''
  }

  function expectTheOneSentenceEach(): void {
    expect(screen.getByText(PANE)).toBeInTheDocument()
    expect(screen.getByText(REASON)).toBeInTheDocument()
    for (const old of GONE) expect(document.body).not.toHaveTextContent(old)
    // The pane stays where the person put it: nothing the host says later moves it.
    expect(paneShown()).toBe('semantic')
  }

  it('says_the_one_sentence_each_for_a_session_in_which_the_host_says_an_agent_works', async () => {
    await openedOnTheConversation((_port, controls) => controls.addWorkingSession())
    expect(await screen.findByText(PANE)).toBeInTheDocument()
    expectTheOneSentenceEach()
  })

  it('says_the_one_sentence_each_for_a_session_in_which_no_agent_is_known', async () => {
    await openedOnTheConversation(aShell)
    expect(await screen.findByText(PANE)).toBeInTheDocument()
    expectTheOneSentenceEach()
  })

  it('says_the_one_sentence_each_after_a_finished_turn_with_no_state_left_to_read', async () => {
    // The host's push has said that the agent finished a turn; the session's listing then holds no
    // application state, and no agent's conversation is bound.
    await openedOnTheConversation(async (port, controls) => {
      const shell = await aShell(port, controls)
      controls.records.raiseAgentWaiting(shell, 'finished', 'Claude Code finished a turn')
      return shell
    })
    expect(await screen.findByText(PANE)).toBeInTheDocument()
    expectTheOneSentenceEach()
  })
})
