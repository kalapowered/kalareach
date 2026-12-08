/**
 * A request that the phone's sheet draws is never drawn without its answers. Where no foot stands to
 * hold them (a parent that gives none, or the first paint before the sheet has made it), the safety
 * sentence and every decision are drawn in place, at the end of the request, and each still commits.
 */

import { cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { useState, type ReactNode } from 'react'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { ApprovalRequests, type PinnedRequest } from '../../src/views/Approvals'
import { QuestionRequests } from '../../src/views/Questions'

afterEach(() => {
  cleanup()
})

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** A parent that holds the first request that is listed and gives the request no foot. */
function WithoutFoot({ children }: { readonly children: (pin: PinnedRequest) => ReactNode }): ReactNode {
  const [held, setHeld] = useState<string | null>(null)
  const pin: PinnedRequest = {
    id: held,
    onListed: (ids) => {
      setHeld((now) => now ?? ids[0] ?? null)
    },
    locked: { has: () => false },
    lock: () => 1,
    unlock: () => undefined,
    refused: () => undefined,
    settled: () => undefined,
    followed: () => undefined,
    onAsker: () => undefined,
    foot: null,
    // A parent that makes no foot keeps no clock: every press counts.
    guard: { begin: () => ({}), end: () => true },
    shown: () => undefined,
    fit: 'fits'
  }
  return <>{children(pin)}</>
}

function paired() {
  const { port, controls } = fakeHost()
  controls.reachAsPairedDevice()
  return { port, controls }
}

describe('a request whose parent gives no foot', () => {
  it('draws_the_safety_sentence_and_every_decision_in_place_and_each_commits', async () => {
    const { port } = paired()
    const answers: { readonly resource: string; readonly option: string }[] = []
    const respond = port.approvalRespond.bind(port)
    const wrapped: HostPort = {
      ...port,
      approvalRespond: async (params) => {
        answers.push({ resource: params.resource_id, option: params.option_id })
        return respond(params)
      }
    }
    render(
      <AppProvider port={wrapped}>
        <WithoutFoot>{(pin) => <ApprovalRequests sessionId={SESSION_MAIN} pin={pin} />}</WithoutFoot>
      </AppProvider>
    )
    const approval = await screen.findByTestId('approval')
    const decisions = Array.from(approval.querySelectorAll<HTMLButtonElement>('[data-option]'))
    expect(
      decisions.map((each) => each.getAttribute('data-option')),
      'every decision is drawn, in the order of the data'
    ).toEqual(['approved', 'approved_for_session', 'denied'])
    expect(within(approval).getByTestId('approval-authority')).toHaveTextContent(
      'What you allow, the agent does with its own permissions on this computer.'
    )
    await waitFor(() => {
      for (const each of decisions) expect(each).toBeEnabled()
    })
    await userEvent.click(within(approval).getByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers.map((each) => each.option)).toEqual(['approved'])
    })
  })

  // Each decision is pressed by itself, the last one too: a button that sent another decision's
  // identifier, the first one's say, would pass a case that presses only the first.
  it.each(
    (['pinned', 'desktop'] as const).flatMap((form) =>
      ['approved', 'approved_for_session', 'denied'].map((option): [string, string] => [form, option])
    )
  )(
    'sends_the_identifiers_of_the_request_and_of_the_pressed_decision_once_in_the_%s_form_for_%s',
    async (form, option) => {
      const { port } = paired()
      const answers: { readonly resource: string; readonly option: string }[] = []
      const respond = port.approvalRespond.bind(port)
      const wrapped: HostPort = {
        ...port,
        approvalRespond: async (params) => {
          answers.push({ resource: params.resource_id, option: params.option_id })
          return respond(params)
        }
      }
      render(
        <AppProvider port={wrapped}>
          {form === 'desktop' ? (
            <ApprovalRequests sessionId={SESSION_MAIN} />
          ) : (
            <WithoutFoot>{(pin) => <ApprovalRequests sessionId={SESSION_MAIN} pin={pin} />}</WithoutFoot>
          )}
        </AppProvider>
      )
      // The desktop page draws every request that waits; the first stands for them.
      const approval = (await screen.findAllByTestId('approval')).at(0)
      expect(approval, 'a request is drawn').toBeDefined()
      const button = approval?.querySelector<HTMLButtonElement>(`[data-option="${option}"]`) ?? null
      expect(button, `the decision ${option} is drawn`).not.toBeNull()
      if (approval === undefined || button === null) return
      await waitFor(() => {
        expect(button).toBeEnabled()
      })
      await userEvent.click(button)
      await waitFor(() => {
        expect(answers).toHaveLength(1)
      })
      expect(answers).toEqual([{ resource: approval.getAttribute('data-resource'), option }])    }
  )

  it('draws_the_send_of_a_question_in_place_and_it_commits', async () => {
    const { port, controls } = paired()
    render(
      <AppProvider port={port}>
        <WithoutFoot>{(pin) => <QuestionRequests sessionId={SESSION_MAIN} pin={pin} />}</WithoutFoot>
      </AppProvider>
    )
    const question = await screen.findByTestId('question')
    const send = within(question).getByRole('button', { name: 'Send answer' })
    expect(send).toBeDisabled()
    // The question the host lists first asks for words, so an answer stands once words are typed.
    await userEvent.type(within(question).getByRole('textbox', { name: 'Your answer' }), 'v1.2')
    await waitFor(() => {
      expect(send).toBeEnabled()
    })
    await userEvent.click(send)
    await waitFor(() => {
      expect(controls.questions.sent).toHaveLength(1)
    })
  })
})
