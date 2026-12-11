/**
 * The view a phone's session screen opens on (KR-REQ-12.25).
 *
 * A route into a session can name the terminal, so an approval that is answered in the terminal
 * opens the session there. A route that names none waits for the host's answer to whether it serves
 * the session's conversation: the conversation opens where it does (or where the agent is bound),
 * and the terminal opens alone, with no switch, where it does not. The view never moves by itself
 * after that first decision: what the host says of the session later only adds the switch row.
 */

import { afterEach, describe, expect, it } from 'vitest'
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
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
  readonly initialPane?: 'terminal'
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

/** Says whether the host has told which agents the session holds, which the composer's reasons wait for. */
function Known({ sessionId }: { readonly sessionId: string }): ReactNode {
  const { state } = useSession(sessionId)
  return <p data-testid="known">{state.agent.instances === null ? 'unknown' : 'known'}</p>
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

/** The switch between the two views, which is drawn only where the session has a conversation. */
const theSwitch = () => screen.queryByRole('tablist', { name: 'Session view' })

/** The id of a plain shell session that the host lists, in which no agent is known. */
async function aShell(port: HostPort, controls: FakeHostControls): Promise<string> {
  controls.addSessions(1)
  const listed = await port.sessionList({ environment_id: null, include_closed: false })
  return listed.sessions.at(-1)?.session_id ?? ''
}

describe('the view the phone session screen opens on', () => {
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

  it('opens_on_the_chat_when_the_host_serves_a_conversation_and_adds_the_switch', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <OnSession />
      </AppProvider>
    )
    await screen.findByTestId('mobile-conversation')
    expect(paneShown()).toBe('semantic')
    expect(theSwitch()).not.toBeNull()
    expect(screen.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
  })

  it('changes_nothing_when_the_choice_of_the_view_already_shown_is_tapped', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <OnSession />
      </AppProvider>
    )
    await screen.findByTestId('mobile-conversation')
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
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

  it('opens_on_the_terminal_alone_when_the_host_says_none_is_served_and_no_agent_is_bound', async () => {
    const { port, controls } = fakeHost()
    const shell = await aShell(port, controls)
    controls.records.setConversation(shell, 'absent')
    render(
      <AppProvider port={port}>
        <Read sessionId={shell} />
        <OnSession sessionId={shell} />
      </AppProvider>
    )
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
    expect(screen.queryByTestId('mobile-conversation')).toBeNull()
    expect(theSwitch()).toBeNull()
  })

  it('opens_on_the_terminal_alone_when_the_host_refuses_to_say_and_no_agent_is_bound', async () => {
    const { port, controls } = fakeHost()
    const shell = await aShell(port, controls)
    controls.records.setConversation(shell, 'refused')
    render(
      <AppProvider port={port}>
        <OnSession sessionId={shell} />
      </AppProvider>
    )
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
    expect(theSwitch()).toBeNull()
  })

  it('shows_the_chat_when_the_host_says_none_is_served_and_the_agent_is_bound', async () => {
    const { port, controls } = fakeHost()
    controls.records.setConversation(SESSION_MAIN, 'absent')
    render(
      <AppProvider port={port}>
        <OnSession />
      </AppProvider>
    )
    await screen.findByTestId('mobile-conversation')
    expect(paneShown()).toBe('semantic')
    expect(theSwitch()).not.toBeNull()
  })

  it('opens_on_the_chat_at_a_first_visit_as_it_does_at_a_later_one', async () => {
    const { port } = fakeHost()
    const visit = (stage: 'first' | 'away' | 'again'): ReactNode => (
      <AppProvider port={port}>
        <Read sessionId={SESSION_MAIN} />
        {stage === 'away' ? null : <OnSession key={stage} />}
      </AppProvider>
    )
    const { rerender } = render(visit('first'))
    // The agent's read answers after the first drawing: the first decision waits for it, so the
    // view that it makes is the one that the later visit makes.
    await screen.findByTestId('mobile-conversation')
    expect(paneShown()).toBe('semantic')
    rerender(visit('away'))
    rerender(visit('again'))
    await screen.findByTestId('mobile-conversation')
    expect(paneShown()).toBe('semantic')
  })

  it('keeps_a_view_the_route_names_when_the_agent_is_bound', async () => {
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
    // The switch is there, with the terminal chosen: the route decided, and the host's answer only added the row.
    await screen.findByRole('tablist', { name: 'Session view' })
    expect(screen.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
  })
})

describe('the words of a session whose conversation the host serves while no agent is bound, opened from an address', () => {
  const REASON = 'Messages from the phone do not reach this session. Choose Terminal.'
  const PANE = 'No conversation to show for this session. Choose Terminal.'
  const GONE = [
    'No agent is running in this session.',
    'No messages to show.',
    'Messages from the phone do not reach this agent.',
    'The phone does not show this agent’s conversation.'
  ]

  /** A session of the host's list that holds no agent's conversation but that the host serves one for, opened from its address. */
  async function openedOnTheChat(
    session: (port: HostPort, controls: FakeHostControls) => Promise<string> | string
  ): Promise<void> {
    const { port, controls } = fakeHost()
    const id = await session(port, controls)
    controls.records.setConversation(id, 'served')
    openFromAddress(port, id)
    await waitFor(() => {
      expect(paneShown()).toBe('semantic')
    })
  }

  function expectTheOneSentenceEach(): void {
    expect(screen.getByText(PANE)).toBeInTheDocument()
    expect(screen.getByText(REASON)).toBeInTheDocument()
    for (const old of GONE) expect(document.body).not.toHaveTextContent(old)
    // The view stays where the host's answer put it: nothing the host says later moves it.
    expect(paneShown()).toBe('semantic')
  }

  it('says_the_one_sentence_each_for_a_session_in_which_the_host_says_an_agent_works', async () => {
    await openedOnTheChat((_port, controls) => controls.addWorkingSession())
    expect(await screen.findByText(PANE)).toBeInTheDocument()
    expectTheOneSentenceEach()
  })

  it('says_the_one_sentence_each_for_a_session_in_which_no_agent_is_known', async () => {
    await openedOnTheChat(aShell)
    expect(await screen.findByText(PANE)).toBeInTheDocument()
    expectTheOneSentenceEach()
  })

  it('says_the_one_sentence_each_after_a_finished_turn_with_no_state_left_to_read', async () => {
    // The host's push has said that the agent finished a turn; the session's listing then holds no
    // application state, and no agent's conversation is bound.
    await openedOnTheChat(async (port, controls) => {
      const shell = await aShell(port, controls)
      controls.records.raiseAgentWaiting(shell, 'finished', 'Claude Code finished a turn')
      return shell
    })
    expect(await screen.findByText(PANE)).toBeInTheDocument()
    expectTheOneSentenceEach()
  })
})

describe('the words of a session with no switch', () => {
  // The cases above are the other way: with the switch drawn, a session that holds no agent's conversation says both sentences.
  it('draws_neither_sentence_where_the_host_serves_no_conversation_and_the_terminal_stands_alone', async () => {
    const { port, controls } = fakeHost()
    const shell = await aShell(port, controls)
    controls.records.setConversation(shell, 'absent')
    render(
      <AppProvider port={port}>
        <Known sessionId={shell} />
        <OnSession sessionId={shell} />
      </AppProvider>
    )
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
    // What the composer's reasons wait for has come, and the group above the program's field stands: a sentence that
    // the screen drew would be in it.
    await waitFor(() => {
      expect(screen.getByTestId('known')).toHaveTextContent(/^known$/)
    })
    await waitFor(() => {
      expect(document.querySelector('.ms-above')).not.toBeNull()
    })
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(theSwitch()).toBeNull()
    expect(document.body).not.toHaveTextContent('Messages from the phone do not reach this session.')
    expect(document.body).not.toHaveTextContent('No conversation to show for this session.')
  })
})
