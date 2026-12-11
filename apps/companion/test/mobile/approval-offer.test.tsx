/**
 * An agent that asks for approvals in its terminal is answered there, from the phone too
 * (KR-REQ-12.25).
 *
 * These render the phone's shell against the scripted host, whose instance is one of Claude Code
 * and whose capability records a case sets, on each of the two platforms in turn.
 */

import { afterEach, describe, expect, it } from 'vitest'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { useEffect, type ReactNode } from 'react'

import type { AgentBindingState } from '@kalareach/protocol'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import type { MobilePlatform } from '../../src/mobile/platform'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** What the window holds of the session's agent after an earlier visit has read it. */
const READ_BINDING: AgentBindingState = {
  binding_revision: '4',
  thread_id: 'thread-7',
  turn_id: null,
  profile_id: null,
  mode: 'native_bridge',
  rich_mutations_suspended: false,
  suspension_reason: null
}

/** Leaves the window the binding that an earlier visit to the session would have read. */
function EarlierVisit(): ReactNode {
  const { sessions } = useApp()
  useEffect(() => {
    sessions.update(SESSION_MAIN, (state) => ({ ...state, agent: { ...state.agent, binding: READ_BINDING } }))
  }, [sessions])
  return null
}

const PLATFORMS: readonly MobilePlatform[] = ['ios', 'android']

const FENCE =
  'the record store has a fault, so messages, steering, interrupts and approvals wait until it works again; the terminal goes on working'
const SENTENCE =
  'The record store has a fault, so messages, steering, interrupts and approvals wait until it works again; the terminal goes on working.'
const NO_RECORD =
  'This device cannot answer Claude Code’s approvals. Channels has not shown that it is on for this session.'

/** Starts the phone's shell as `arrange` leaves the host, on the inbox or inside the session. */
function start(
  surface: MobilePlatform,
  arrange: (controls: FakeHostControls) => void,
  {
    channel = true,
    inSession = false,
    read = false,
    unreadable = false
  }: { channel?: boolean; inSession?: boolean; read?: boolean; unreadable?: boolean } = {}
): FakeHostControls {
  const { port: hostPort, controls } = fakeHost()
  // A host whose conversation cannot be read: the session's agent is never bound in the window.
  const port = unreadable
    ? {
        ...hostPort,
        agentSnapshot: () =>
          Promise.reject({ code: 'RESOURCE_UNAVAILABLE', message: 'This host cannot be contacted right now.' })
      }
    : hostPort
  if (channel) controls.records.useChannel(SESSION_MAIN, 0)
  arrange(controls)
  if (inSession) window.history.replaceState({}, '', `/?session=${SESSION_MAIN}`)
  render(
    <AppProvider port={port}>
      {read ? <EarlierVisit /> : null}
      <MobileApp surface={surface} storage={null} />
    </AppProvider>
  )
  return controls
}

afterEach(() => {
  window.history.replaceState({}, '', '/')
})

/** The pane the session screen shows. */
const paneShown = () => document.querySelector('[data-pane]')?.getAttribute('data-pane') ?? null

/** Opens the inbox row of the approval and gives its card in the sheet. */
async function openCard(): Promise<HTMLElement> {
  const row = await screen.findByRole('button', {
    name: /Waiting for you\. Codex asks to run scripts\/release\.sh --publish/
  })
  await userEvent.click(row)
  return screen.findByTestId('approval')
}

describe.each(PLATFORMS)('the %s inbox sheet of an approval that cannot be answered here', (surface) => {
  it('offers_the_terminal_beside_the_disabled_decisions_in_the_conversations_words', async () => {
    start(surface, (controls) => {
      controls.records.withoutCapability(SESSION_MAIN, 'agent.approval')
    })
    const approval = await openCard()
    // The decisions stand in the sheet's foot; the way to the terminal stands with the request.
    expect(screen.getByRole('button', { name: 'Allow once' })).toBeDisabled()
    const offer = await within(approval).findByTestId('approval-offer')
    expect(offer).toHaveTextContent('Claude Code asks for approvals in its terminal. Answer them there.')
    expect(within(offer).getByTestId('approval-offer-reason')).toHaveTextContent(NO_RECORD)
    expect(within(approval).queryByTestId('approval-unavailable')).toBeNull()
    await userEvent.click(within(offer).getByRole('button', { name: 'Open the terminal' }))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
  })

  it('gives_the_hosts_reason_for_a_suspension_as_a_sentence', async () => {
    start(surface, (controls) => {
      controls.records.suspend(SESSION_MAIN, FENCE)
    })
    const approval = await openCard()
    const offer = await within(approval).findByTestId('approval-offer')
    expect(within(offer).getByTestId('approval-offer-reason')).toHaveTextContent(SENTENCE)
    await userEvent.click(within(offer).getByRole('button', { name: 'Open the terminal' }))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
  })

  it('keeps_the_offer_and_shows_the_failure_apart_when_the_request_cannot_be_read', async () => {
    start(surface, (controls) => {
      controls.records.suspend(SESSION_MAIN, FENCE)
      controls.records.refuseInspection(SESSION_MAIN, 'The record store cannot be read.')
    })
    const approval = await openCard()
    const offer = await within(approval).findByTestId('approval-offer')
    expect(within(offer).getByTestId('approval-offer-reason')).toHaveTextContent(SENTENCE)
    expect(within(approval).getByTestId('approval-inspection-failed')).toHaveTextContent(
      'The record store cannot be read.'
    )
    expect(screen.queryByRole('button', { name: 'Allow once' })).toBeNull()
    await userEvent.click(within(offer).getByRole('button', { name: 'Open the terminal' }))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
  })

  it('without_the_right_to_type_the_sheet_says_so_and_offers_no_button', async () => {
    start(surface, (controls) => {
      controls.records.withoutCapability(SESSION_MAIN, 'agent.approval')
      controls.setRights(['session.view', 'agent.prompt'])
    })
    const approval = await openCard()
    const offer = await within(approval).findByTestId('approval-offer')
    expect(offer).toHaveTextContent(
      'This device cannot type in the terminal, so it cannot answer Claude Code’s approvals.'
    )
    expect(within(offer).queryByRole('button')).toBeNull()
  })

  it('a_live_channel_leaves_the_sheet_without_an_offer', async () => {
    start(surface, () => undefined)
    const approval = await openCard()
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Allow once' })).toBeEnabled()
    })
    expect(within(approval).queryByTestId('approval-offer')).toBeNull()
  })

  it('an_agent_that_does_not_use_channels_gets_no_offer_in_the_sheet', async () => {
    start(
      surface,
      (controls) => {
        controls.records.withoutCapability(SESSION_MAIN, 'agent.approval')
      },
      { channel: false }
    )
    const approval = await openCard()
    await within(approval).findByTestId('approval-unavailable')
    expect(within(approval).queryByTestId('approval-offer')).toBeNull()
  })

  it('the_footer_opens_the_session_on_its_terminal_when_no_conversation_is_read', async () => {
    start(
      surface,
      (controls) => {
        controls.records.withoutCapability(SESSION_MAIN, 'agent.approval')
        // The host serves no conversation of this session and none of its agent is read, so there is
        // none to open it on: a bound agent would have the screen open on Chat.
        controls.records.setConversation(SESSION_MAIN, 'absent')
      },
      { unreadable: true }
    )
    await openCard()
    await userEvent.click(screen.getByRole('button', { name: 'Open the session' }))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
    expect(screen.queryByTestId('mobile-conversation')).toBeNull()
  })

  it('the_footer_opens_the_session_on_its_conversation_when_the_agent_was_read_before', async () => {
    start(
      surface,
      (controls) => {
        controls.records.withoutCapability(SESSION_MAIN, 'agent.approval')
      },
      { read: true }
    )
    await openCard()
    await userEvent.click(screen.getByRole('button', { name: 'Open the session' }))
    await screen.findByTestId('mobile-conversation')
    expect(paneShown()).toBe('semantic')
  })
})

describe.each(PLATFORMS)('the %s session screen of an agent that asks for approvals in its terminal', (surface) => {
  /** The screen opens on its terminal, so the conversation is taken first. */
  const inConversation = async (): Promise<void> => {
    await userEvent.click(await screen.findByRole('tab', { name: 'Chat' }))
  }
  const notice = async () => {
    await inConversation()
    return await screen.findByRole('region', { name: 'Approvals' })
  }

  it('draws_the_notice_the_desktop_draws_and_offers_the_terminal', async () => {
    start(
      surface,
      (controls) => {
        controls.records.withoutCapability(SESSION_MAIN, 'agent.approval')
      },
      { inSession: true }
    )
    const region = await notice()
    expect(region).toHaveTextContent('Claude Code asks for approvals in its terminal. Answer them there.')
    expect(within(region).getByTestId('approval-offer-reason')).toHaveTextContent(NO_RECORD)
    expect(paneShown()).toBe('semantic')
    await userEvent.click(within(region).getByRole('button', { name: 'Open the terminal' }))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
    expect(screen.queryByRole('region', { name: 'Approvals' })).toBeNull()
  })

  it('gives_the_hosts_reason_for_a_suspension_as_a_sentence', async () => {
    start(surface, (controls) => controls.records.suspend(SESSION_MAIN, FENCE), { inSession: true })
    const region = await notice()
    expect(within(region).getByTestId('approval-offer-reason')).toHaveTextContent(SENTENCE)
  })

  it('keeps_the_notice_and_offers_the_terminal_for_a_request_nothing_has_read', async () => {
    start(surface, (controls) => controls.records.holdUnread(SESSION_MAIN, 1), { inSession: true })
    const region = await notice()
    expect(within(region).getByTestId('approval-offer-reason')).toHaveTextContent(
      'Claude Code is waiting on a request that this host could not read, so it cannot be answered from here.'
    )
    await userEvent.click(within(region).getByRole('button', { name: 'Open the terminal' }))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
  })

  it('without_the_right_to_type_it_offers_no_button', async () => {
    start(
      surface,
      (controls) => {
        controls.records.withoutCapability(SESSION_MAIN, 'agent.approval')
        controls.setRights(['session.view', 'agent.prompt'])
      },
      { inSession: true }
    )
    const region = await notice()
    expect(region).toHaveTextContent(
      'This device cannot type in the terminal, so it cannot answer Claude Code’s approvals.'
    )
    expect(within(region).queryByRole('button')).toBeNull()
  })

  it('a_live_channel_shows_no_notice', async () => {
    start(surface, () => undefined, { inSession: true })
    await inConversation()
    await screen.findByTestId('mobile-conversation')
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(screen.queryByRole('region', { name: 'Approvals' })).toBeNull()
  })

  it('an_agent_that_does_not_use_channels_gets_no_notice', async () => {
    start(
      surface,
      (controls) => {
        controls.records.withoutCapability(SESSION_MAIN, 'agent.approval')
      },
      { channel: false, inSession: true }
    )
    await inConversation()
    await screen.findByTestId('mobile-conversation')
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(screen.queryByRole('region', { name: 'Approvals' })).toBeNull()
  })

  it('without_a_connection_the_notice_offers_no_terminal_button', async () => {
    const controls = start(
      surface,
      (each) => {
        each.records.withoutCapability(SESSION_MAIN, 'agent.approval')
      },
      { inSession: true }
    )
    await notice()
    act(() => {
      controls.setConnected(false)
    })
    await waitFor(() => {
      expect(screen.getByRole('region', { name: 'Approvals' })).toHaveTextContent(
        'This device is not connected, so it cannot answer Claude Code’s approvals.'
      )
    })
    expect(within(screen.getByRole('region', { name: 'Approvals' })).queryByRole('button')).toBeNull()
  })
})
