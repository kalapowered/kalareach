/**
 * The view a phone's session screen opens on (KR-REQ-12.25).
 *
 * A route into a session can name the terminal, so an approval that is answered in the terminal
 * opens the session there. A route that names none opens the conversation, whatever the host says of
 * the session, and both views are always offered. Where no agent is bound the conversation holds the
 * palette of agent starts, and no field to write in; where an agent is bound and no conversation is
 * served it says that the agent shows in Terminal. The view never moves by itself.
 */

import { afterEach, describe, expect, it } from 'vitest'
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider, useSession } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostPort, SessionStanding } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { IN_TERMINAL_WORDS, NO_LIVE_SCREEN_WORDS } from '../../src/mobile/session/palette-rules'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import type { ReactNode } from 'react'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SHARE = '5d0e2a40-77aa-4b2c-9d3e-000000000901'

/** The standing of a share that holds the view and the input and not the live screen. */
const SHARE_WITHOUT_LIVE_SCREEN: SessionStanding = {
  state: 'open',
  via: 'share',
  grant_id: SHARE,
  actions: ['session.view', 'terminal.input'],
  includes_live_screen: false,
  history_from_ms: null,
  ends_at_ms: null
}

afterEach(() => {
  cleanup()
})

function OnSession({
  initialPane,
  sessionId = SESSION_MAIN,
  grantId = null
}: {
  readonly initialPane?: 'terminal'
  readonly sessionId?: string
  readonly grantId?: string | null
}): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={sessionId}
      grantId={grantId}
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

/** The switch between the two views, which every session draws. */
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

  it('opens_on_the_chat_with_the_switch_and_the_palette_where_the_host_says_none_is_served_and_no_agent_is_bound', async () => {
    const { port, controls } = fakeHost()
    const shell = await aShell(port, controls)
    controls.records.setConversation(shell, 'absent')
    render(
      <AppProvider port={port}>
        <Read sessionId={shell} />
        <OnSession sessionId={shell} />
      </AppProvider>
    )
    await screen.findByTestId('palette')
    expect(paneShown()).toBe('semantic')
    expect(screen.getByTestId('mobile-conversation')).toBeInTheDocument()
    expect(theSwitch()).not.toBeNull()
    expect(screen.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByRole('group', { name: 'Terminal shortcuts' })).toBeInTheDocument()
  })

  it('opens_on_the_chat_with_the_switch_and_the_palette_where_the_host_refuses_to_say_and_no_agent_is_bound', async () => {
    const { port, controls } = fakeHost()
    const shell = await aShell(port, controls)
    controls.records.setConversation(shell, 'refused')
    render(
      <AppProvider port={port}>
        <OnSession sessionId={shell} />
      </AppProvider>
    )
    await screen.findByTestId('palette')
    expect(paneShown()).toBe('semantic')
    expect(theSwitch()).not.toBeNull()
  })

  it('shows_the_chat_when_the_host_says_none_is_served_and_the_agent_is_bound_and_says_that_it_shows_in_terminal', async () => {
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
    expect(await screen.findByText('This agent shows in Terminal.')).toBeInTheDocument()
    expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
  })

  it('says_the_one_line_where_the_host_offers_no_agent', async () => {
    const { port, controls } = fakeHost()
    controls.offerAgents(0)
    const shell = await aShell(port, controls)
    controls.records.setConversation(shell, 'absent')
    render(
      <AppProvider port={port}>
        <OnSession sessionId={shell} />
      </AppProvider>
    )
    expect(await screen.findByText('No terminal shortcuts for this session.')).toBeInTheDocument()
    expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
  })

  it('draws_no_palette_and_makes_no_claim_before_the_surface_is_read', async () => {
    const { port, controls } = fakeHost()
    const shell = await aShell(port, controls)
    controls.records.setConversation(shell, 'absent')
    controls.hold('launchSurface')
    render(
      <AppProvider port={port}>
        <OnSession sessionId={shell} />
      </AppProvider>
    )
    await screen.findByTestId('mobile-conversation')
    expect(screen.queryByTestId('palette')).toBeNull()
    expect(document.body).not.toHaveTextContent('No terminal shortcuts for this session.')
    expect(document.body).not.toHaveTextContent('This agent shows in Terminal.')
  })

  it('draws_the_palette_after_the_history_of_an_agent_that_has_ended_and_never_before_it', async () => {
    const { port } = fakeHost()
    const listed = port.sessionAgents.bind(port)
    let ended = false
    // The host's list of the session's agents once the agent that wrote the history has ended: the history stays.
    const wrapped: HostPort = {
      ...port,
      sessionAgents: async (sessionId, opening) => {
        const found = await listed(sessionId, opening)
        if (!ended) return found
        const instances = found.instances.instances.map((each) => ({ ...each, ended_at: each.started_at }))
        return { ...found, instances: { ...found.instances, instances } }
      }
    }
    render(
      <AppProvider port={wrapped}>
        <OnSession />
      </AppProvider>
    )
    await waitFor(
      () => {
        expect(document.querySelector('[data-row]')).not.toBeNull()
      },
      { timeout: 8000 }
    )
    expect(screen.queryByTestId('palette')).toBeNull()
    ended = true
    const palette = await screen.findByTestId('palette', {}, { timeout: 8000 })
    const stream = screen.getByTestId('mobile-conversation')
    const rows = Array.from(stream.querySelectorAll('[data-row]'))
    expect(rows.length).toBeGreaterThan(0)
    // The order on the page: every row of the history comes before the palette, and the palette closes the stream.
    for (const row of rows) {
      expect(row.compareDocumentPosition(palette) & Node.DOCUMENT_POSITION_FOLLOWING).not.toBe(0)
    }
    expect(stream.lastElementChild).toBe(palette)
  })

  it('shows_the_terminal_by_the_act_beside_the_line_that_says_it_shows_in_terminal', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.records.setConversation(SESSION_MAIN, 'absent')
    render(
      <AppProvider port={port}>
        <OnSession />
      </AppProvider>
    )
    await screen.findByText('This agent shows in Terminal.')
    await person.click(screen.getByRole('button', { name: 'Terminal' }))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
  })

  it('says_that_the_share_has_no_live_screen_and_not_that_the_agent_shows_in_terminal_where_an_agent_is_bound', async () => {
    const { port, controls } = fakeHost()
    controls.standings.answerOpens(SESSION_MAIN, SHARE_WITHOUT_LIVE_SCREEN)
    controls.records.setConversation(SESSION_MAIN, 'absent')
    render(
      <AppProvider port={port}>
        <OnSession grantId={SHARE} />
      </AppProvider>
    )
    await screen.findByTestId('mobile-conversation')
    // An agent is bound and no conversation is served. Where the terminal can be shown the line says that the agent
    // shows there; where the share holds no live screen the terminal is not there, so no line sends the person to it.
    expect(await screen.findByTestId('palette-reason', {}, { timeout: 8000 })).toHaveTextContent(NO_LIVE_SCREEN_WORDS)
    expect(document.body).not.toHaveTextContent(IN_TERMINAL_WORDS)
    expect(screen.queryByRole('button', { name: 'Terminal' })).toBeNull()
  })

  it('says_that_the_share_has_no_live_screen_before_the_palette_is_read_where_no_agent_is_bound', async () => {
    const { port, controls } = fakeHost()
    const shell = await aShell(port, controls)
    controls.standings.answerOpens(shell, SHARE_WITHOUT_LIVE_SCREEN)
    controls.records.setConversation(shell, 'absent')
    // The palette's read never answers: the line of the share does not wait for it.
    controls.hold('launchSurface')
    render(
      <AppProvider port={port}>
        <OnSession sessionId={shell} grantId={SHARE} />
      </AppProvider>
    )
    expect(await screen.findByTestId('palette-reason', {}, { timeout: 8000 })).toHaveTextContent(NO_LIVE_SCREEN_WORDS)
    expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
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
    // The conversation shows first at every visit: nothing that the host answers after the first
    // drawing moves the view.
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
    // The route names the terminal, so it is shown; the switch already stands, and the host's answer changes nothing.
    await screen.findByRole('tablist', { name: 'Session view' })
    expect(screen.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
  })
})

describe('the conversation of a session whose conversation the host serves while no agent is bound, opened from an address', () => {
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

  /** No agent is bound: the palette stands, no field is drawn, and neither sentence of the old screen is said. */
  function expectThePaletteAndNoField(): void {
    expect(screen.getByTestId('palette')).toBeInTheDocument()
    expect(screen.queryByLabelText('Message this session')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Send' })).toBeNull()
    expect(document.body).not.toHaveTextContent(PANE)
    expect(document.body).not.toHaveTextContent(REASON)
    for (const old of GONE) expect(document.body).not.toHaveTextContent(old)
    // The view stays on the conversation: nothing the host says later moves it.
    expect(paneShown()).toBe('semantic')
  }

  it('draws_the_palette_and_no_field_for_a_session_in_which_the_host_says_an_agent_works', async () => {
    await openedOnTheChat((_port, controls) => controls.addWorkingSession())
    await screen.findByTestId('palette')
    expectThePaletteAndNoField()
  })

  it('draws_the_palette_and_no_field_for_a_session_in_which_no_agent_is_known', async () => {
    await openedOnTheChat(aShell)
    await screen.findByTestId('palette')
    expectThePaletteAndNoField()
  })

  it('draws_the_palette_and_no_field_after_a_finished_turn_with_no_state_left_to_read', async () => {
    // The host's push has said that the agent finished a turn; the session's listing then holds no
    // application state, and no agent's conversation is bound.
    await openedOnTheChat(async (port, controls) => {
      const shell = await aShell(port, controls)
      controls.records.raiseAgentWaiting(shell, 'finished', 'Claude Code finished a turn')
      return shell
    })
    await screen.findByTestId('palette')
    expectThePaletteAndNoField()
  })
})

describe('the terminal view of a session with no agent', () => {
  it('says_neither_sentence_of_the_old_screen_where_the_person_chose_the_terminal', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    const shell = await aShell(port, controls)
    controls.records.setConversation(shell, 'absent')
    render(
      <AppProvider port={port}>
        <Known sessionId={shell} />
        <OnSession sessionId={shell} />
      </AppProvider>
    )
    await screen.findByTestId('palette')
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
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
    expect(theSwitch()).not.toBeNull()
    expect(document.body).not.toHaveTextContent('Messages from the phone do not reach this session.')
    expect(document.body).not.toHaveTextContent('No conversation to show for this session.')
  })
})
