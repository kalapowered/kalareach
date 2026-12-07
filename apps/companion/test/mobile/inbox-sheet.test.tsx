/**
 * The sheet in which one request is answered: it answers the request it opened with, however the
 * list of requests changes while it is open, it locks while an answer is on its way, and it steps to
 * the next request only after the present one has ended (KR-REQ-13.07).
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import type { AgentApprovalInspectResult, PendingResource } from '@kalareach/protocol'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
})

const SECOND = 'second-request'
const SECOND_WORDS = 'pnpm lint'

/**
 * A host whose session can come to hold a second approval, newer than the first, and whose answers
 * are written down and can be held back.
 */
function scripted() {
  const { port } = fakeHost()
  const state = { second: false }
  const answers: string[] = []
  let gate: Promise<void> | null = null
  let open: () => void = () => undefined
  let template: PendingResource | null = null
  let firstRead: AgentApprovalInspectResult | null = null

  const listed = port.sessionAgents.bind(port)
  const inspect = port.approvalInspect.bind(port)
  const respond = port.approvalRespond.bind(port)

  const wrapped: HostPort = {
    ...port,
    sessionAgents: async (sessionId, opening) => {
      const found = await listed(sessionId, opening)
      template ??=
        found.resources.find((each) => each.kind === 'approval' && each.state === 'pending') ?? null
      if (!state.second || template === null) return found
      const newer: PendingResource = {
        ...template,
        resource_id: SECOND,
        recorded_at: String(Number(template.recorded_at) + 1000)
      }
      return { ...found, resources: [...found.resources, newer] }
    },
    approvalInspect: async (params) => {
      if (params.resource_id !== SECOND) {
        const found = await inspect(params)
        firstRead ??= found
        return found
      }
      if (firstRead === null) throw new Error('the first request was never read')
      return {
        ...firstRead,
        decoding: {
          ...firstRead.decoding,
          projection: { ...firstRead.decoding.projection, summary: SECOND_WORDS }
        }
      }
    },
    approvalRespond: async (params) => {
      answers.push(params.resource_id)
      if (gate !== null) await gate
      return respond(params)
    }
  }

  return {
    port: wrapped,
    state,
    answers,
    /** From now on an answer waits until `release` is called. */
    hold: () => {
      gate = new Promise<void>((resolve) => {
        open = resolve
      })
    },
    release: () => {
      open()
    }
  }
}

/** Starts the phone on its inbox and opens the sheet of the first approval. */
async function openSheet(port: HostPort): Promise<HTMLElement> {
  render(
    <AppProvider port={port}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
  await userEvent.click(
    await screen.findByRole('button', {
      name: /Waiting for you\. Codex asks to run scripts\/release\.sh --publish/
    })
  )
  return screen.findByTestId('approval')
}

/** Has every read that happens while the page is shown happen now. */
async function readNow(): Promise<void> {
  await act(async () => {
    document.dispatchEvent(new Event('visibilitychange'))
    await Promise.resolve()
  })
}

describe('the sheet holds one request', () => {
  it('the_sheet_answers_the_request_it_shows_when_a_newer_one_arrives', async () => {
    const { port, state, answers } = scripted()
    const approval = await openSheet(port)
    const opened = approval.getAttribute('data-resource')
    expect(opened).not.toBeNull()
    expect(opened).not.toBe(SECOND)

    // A newer request arrives, and the sheet reads the session's requests again.
    state.second = true
    await readNow()
    const step = await screen.findByTestId('needs-you-step')
    expect(step).toHaveTextContent(/^Request \d of 2$/)

    // It still shows the request it opened with, and only that one.
    const shown = screen.getAllByTestId('approval')
    expect(shown).toHaveLength(1)
    expect(shown[0]).toHaveAttribute('data-resource', opened)
    expect(screen.queryByText(SECOND_WORDS)).toBeNull()

    await userEvent.click(within(shown[0]).getByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })
    expect(answers[0]).toBe(opened)
  })

  it('a_second_press_sends_nothing_while_an_answer_is_on_its_way', async () => {
    const { port, answers, hold, release } = scripted()
    hold()
    const approval = await openSheet(port)
    const allow = await within(approval).findByRole('button', { name: 'Allow once' })
    await userEvent.click(allow)
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })
    // The decision is locked until the host has answered, so a second press is no second answer.
    expect(allow).toBeDisabled()
    await userEvent.click(allow)
    await userEvent.click(allow)
    expect(answers).toHaveLength(1)
    release()
  })

  it('steps_to_the_next_request_only_after_the_present_one_has_ended', async () => {
    const { port, state, answers } = scripted()
    const approval = await openSheet(port)
    const opened = approval.getAttribute('data-resource')
    state.second = true
    await readNow()
    await screen.findByTestId('needs-you-step')
    // Nothing offers the next request while the present one waits.
    expect(screen.queryByRole('button', { name: /^Next request/ })).toBeNull()

    await userEvent.click(within(approval).getByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toEqual([opened])
    })
    await screen.findByTestId('needs-you-ended')
    // The next request has not taken the place of the one that ended: the person steps to it.
    expect(screen.queryByText(SECOND_WORDS)).toBeNull()
    await userEvent.click(await screen.findByRole('button', { name: /^Next request/ }))
    expect(await screen.findByText(SECOND_WORDS)).toBeInTheDocument()
    expect(screen.getByTestId('approval')).toHaveAttribute('data-resource', SECOND)
  })
})
