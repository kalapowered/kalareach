/**
 * What an approval offers after the answer to it failed. The answer left with the call, so the
 * failure's own word of what is known of it decides: the computer's refusal and a call that never
 * left give the request back, and a failure of which nothing is known holds it, in the page's own
 * words, since the answer may have arrived. A request with no list of its own to hold it (the
 * desktop's) stays locked until a read no longer lists it.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { useState, type ReactNode } from 'react'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider, useApp } from '../src/app/state'
import { FakeHostError, fakeHost } from '../src/host/fake'
import type { HostPort } from '../src/host/port'
import { ANSWER_UNKNOWN_WORDS } from '../src/model/receipts'
import { ApprovalRequests, type PinnedRequest } from '../src/views/Approvals'

afterEach(() => {
  cleanup()
})

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const WORDS = 'This device may not answer.'

/** What the passing message says. */
function Said(): ReactNode {
  const { toast } = useApp()
  return <p data-testid="said">{toast?.text ?? ''}</p>
}

/** A parent that holds the first request that is listed and records what is done to its lock. */
function Spied({
  calls,
  children
}: {
  readonly calls: string[]
  readonly children: (pin: PinnedRequest) => ReactNode
}): ReactNode {
  const [held, setHeld] = useState<string | null>(null)
  const pin: PinnedRequest = {
    id: held,
    onListed: (ids) => {
      setHeld((now) => now ?? ids[0] ?? null)
    },
    locked: { has: () => false },
    lock: () => 1,
    unlock: () => {
      calls.push('unlock')
    },
    refused: () => {
      calls.push('refused')
    },
    settled: (_id, how) => {
      calls.push(`settled ${how}`)
    },
    followed: () => undefined,
    onAsker: () => undefined,
    foot: null,
    guard: { begin: () => ({}), end: () => true },
    shown: () => undefined,
    fit: 'fits'
  }
  return <>{children(pin)}</>
}

/** A host this device is paired with, whose reply to the answer of an approval is `reply`. */
function replying(reply: () => ReturnType<HostPort['approvalRespond']>): {
  readonly port: HostPort
  readonly asked: string[]
  readonly inspected: { count: number }
} {
  const { port, controls } = fakeHost()
  controls.reachAsPairedDevice()
  const asked: string[] = []
  const inspected = { count: 0 }
  return {
    port: {
      ...port,
      approvalInspect: (params) => {
        inspected.count += 1
        return port.approvalInspect(params)
      },
      approvalRespond: (params) => {
        asked.push(params.option_id)
        return reply()
      }
    },
    asked,
    inspected
  }
}

/** A host whose answer to an approval fails as `known` says: the one member that differs. */
function failing(known: 'refused' | 'not_sent' | 'unknown') {
  return replying(() => Promise.reject(new FakeHostError('PERMISSION_DENIED', WORDS, known).toPayload()))
}

/**
 * A host whose reply to an answer is an answer that holds only the action's identifier, as the
 * native side gives a reply that was lost (`lost`) and the worker's own word that it cannot say
 * (not `lost`): nothing says what became of the answer, and it is not a failure.
 */
function replyingNothing(lost: boolean) {
  return replying(() =>
    Promise.resolve({ receipt: null, value: null, action_id: 'action-1', answer_lost: lost })
  )
}

/** Lets every answer that is on its way reach the page: a macrotask passes after every microtask. */
async function settle(): Promise<void> {
  await act(async () => {
    await new Promise<void>((resolve) => setTimeout(resolve, 0))
  })
}

/** The decision buttons of a request. */
function decisions(approval: HTMLElement): HTMLButtonElement[] {
  return Array.from(approval.querySelectorAll<HTMLButtonElement>('[data-option]'))
}

describe('the words of an answer of which nothing is known', () => {
  it('say the one way on and where it is done, with no word of trying again and none of the host confirming', () => {
    expect(ANSWER_UNKNOWN_WORDS).toBe(
      'Not known if your answer arrived. If it still waits, answer it in the terminal.'
    )
    expect(ANSWER_UNKNOWN_WORDS).not.toMatch(/again|confirm/i)
  })
})

describe("an approval in the phone's sheet whose answer failed", () => {
  for (const known of ['refused', 'not_sent', 'unknown'] as const) {
    it(`${known === 'unknown' ? 'settles the request as unsure and says that nothing is known' : 'frees the request and says the failure’s words'} where the failure says ${known}`, async () => {
      const { port, asked } = failing(known)
      const calls: string[] = []
      render(
        <AppProvider port={port}>
          <Spied calls={calls}>{(pin) => <ApprovalRequests sessionId={SESSION_MAIN} pin={pin} />}</Spied>
          <Said />
        </AppProvider>
      )
      const approval = await screen.findByTestId('approval')
      await waitFor(() => {
        for (const each of decisions(approval)) expect(each).toBeEnabled()
      })
      await userEvent.click(within(approval).getByRole('button', { name: 'Allow once' }))
      await waitFor(() => {
        expect(calls).toHaveLength(1)
      })

      // Only a failure of which nothing is known keeps the request locked; a refusal and a call
      // that never left free it for the next answer.
      expect(calls).toEqual([known === 'unknown' ? 'settled unsure' : 'unlock'])
      if (known === 'unknown') {
        expect(screen.getByTestId('said')).toHaveTextContent(ANSWER_UNKNOWN_WORDS)
        expect(screen.getByTestId('said')).not.toHaveTextContent(WORDS)
      } else {
        expect(screen.getByTestId('said')).toHaveTextContent(WORDS)
        expect(screen.getByTestId('said')).not.toHaveTextContent(ANSWER_UNKNOWN_WORDS)
      }
      expect(asked).toEqual(['approved'])
    })
  }

  for (const lost of [true, false]) {
    it(`settles the request as unsure where the reply is an answer with only an action, ${lost ? 'lost' : 'the worker cannot say'}`, async () => {
      const { port, asked } = replyingNothing(lost)
      const calls: string[] = []
      render(
        <AppProvider port={port}>
          <Spied calls={calls}>{(pin) => <ApprovalRequests sessionId={SESSION_MAIN} pin={pin} />}</Spied>
          <Said />
        </AppProvider>
      )
      const approval = await screen.findByTestId('approval')
      await waitFor(() => {
        for (const each of decisions(approval)) expect(each).toBeEnabled()
      })
      await userEvent.click(within(approval).getByRole('button', { name: 'Allow once' }))
      await waitFor(() => {
        expect(calls).toHaveLength(1)
      })
      expect(calls).toEqual(['settled unsure'])
      // The answer form says what the failure form says: one line, with no word of trying again.
      await waitFor(() => {
        expect(screen.getByTestId('said')).toHaveTextContent(ANSWER_UNKNOWN_WORDS)
      })
      expect(asked).toEqual(['approved'])
    })
  }
})

describe("an approval in the desktop's list whose answer failed", () => {
  for (const known of ['refused', 'not_sent', 'unknown'] as const) {
    it(`${known === 'unknown' ? 'keeps the request locked through the next read and says that nothing is known' : 'gives the request back with the failure’s words'} where the failure says ${known}`, async () => {
      const { port, asked, inspected } = failing(known)
      render(
        <AppProvider port={port}>
          <ApprovalRequests sessionId={SESSION_MAIN} />
          <Said />
        </AppProvider>
      )
      const approval = (await screen.findAllByTestId('approval')).at(0)
      expect(approval, 'a request is drawn').toBeDefined()
      if (approval === undefined) return
      await waitFor(() => {
        for (const each of decisions(approval)) expect(each).toBeEnabled()
      })
      await userEvent.click(within(approval).getByRole('button', { name: 'Allow once' }))
      await waitFor(() => {
        expect(asked).toHaveLength(1)
      })
      await waitFor(() => {
        expect(screen.getByTestId('said')).not.toHaveTextContent(/^$/)
      })

      if (known === 'unknown') {
        expect(screen.getByTestId('said')).toHaveTextContent(ANSWER_UNKNOWN_WORDS)
        // The answer left a read behind it; the request is still listed by it, and still locked.
        const after = inspected.count
        await waitFor(() => {
          expect(inspected.count).toBeGreaterThan(after)
        })
        await settle()
        const same = (await screen.findAllByTestId('approval')).find(
          (each) => each.getAttribute('data-resource') === approval.getAttribute('data-resource')
        )
        expect(same, 'the request is still listed').toBeDefined()
        if (same !== undefined) {
          for (const each of decisions(same)) expect(each).toBeDisabled()
          // The next press sends nothing.
          await userEvent.click(within(same).getByRole('button', { name: 'Allow once' }))
          await settle()
        }
      } else {
        expect(screen.getByTestId('said')).toHaveTextContent(WORDS)
        await settle()
        for (const each of decisions(approval)) expect(each).toBeEnabled()
      }
      expect(asked).toHaveLength(1)
    })
  }

  // The native side gives a lost reply, and the worker's own word that it cannot say, as an answer
  // that holds only the action: the request locks as it does for a failure of which nothing is known.
  for (const lost of [true, false]) {
    it(`keeps the request locked through the next read and sends no second answer where the reply is an answer with only an action, ${lost ? 'lost' : 'the worker cannot say'}`, async () => {
      const { port, asked, inspected } = replyingNothing(lost)
      render(
        <AppProvider port={port}>
          <ApprovalRequests sessionId={SESSION_MAIN} />
          <Said />
        </AppProvider>
      )
      const approval = (await screen.findAllByTestId('approval')).at(0)
      expect(approval, 'a request is drawn').toBeDefined()
      if (approval === undefined) return
      await waitFor(() => {
        for (const each of decisions(approval)) expect(each).toBeEnabled()
      })
      await userEvent.click(within(approval).getByRole('button', { name: 'Allow once' }))
      await waitFor(() => {
        expect(asked).toHaveLength(1)
      })
      // The answer form says what the failure form says: one line, with no word of trying again.
      await waitFor(() => {
        expect(screen.getByTestId('said')).toHaveTextContent(ANSWER_UNKNOWN_WORDS)
      })
      // The answer left a read behind it; the request is still listed by it, and still locked.
      const after = inspected.count
      await waitFor(() => {
        expect(inspected.count).toBeGreaterThan(after)
      })
      await settle()
      const same = (await screen.findAllByTestId('approval')).find(
        (each) => each.getAttribute('data-resource') === approval.getAttribute('data-resource')
      )
      expect(same, 'the request is still listed').toBeDefined()
      if (same !== undefined) {
        for (const each of decisions(same)) expect(each).toBeDisabled()
        // The next press sends nothing.
        await userEvent.click(within(same).getByRole('button', { name: 'Allow once' }))
        await settle()
      }
      expect(asked).toHaveLength(1)
    })
  }

  // The reply was lost after the host took the answer: the next read no longer lists the request,
  // and it leaves with the lock, so nothing stays held for it.
  it('lets the request go with the next read where the host took an answer whose reply was lost', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPairedDevice()
    const respond = port.approvalRespond.bind(port)
    const asked: string[] = []
    render(
      <AppProvider
        port={{
          ...port,
          approvalRespond: async (params) => {
            asked.push(params.resource_id)
            await respond(params)
            // eslint-disable-next-line @typescript-eslint/only-throw-error -- a command's failure is data
            throw new FakeHostError('OUTCOME_UNKNOWN', 'The host did not say what became of it.', 'unknown').toPayload()
          }
        }}
      >
        <ApprovalRequests sessionId={SESSION_MAIN} />
        <Said />
      </AppProvider>
    )
    const approval = (await screen.findAllByTestId('approval')).at(0)
    expect(approval, 'a request is drawn').toBeDefined()
    if (approval === undefined) return
    const resource = approval.getAttribute('data-resource')
    await waitFor(() => {
      for (const each of decisions(approval)) expect(each).toBeEnabled()
    })
    await userEvent.click(within(approval).getByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(asked).toEqual([resource])
    })
    expect(await screen.findByText(ANSWER_UNKNOWN_WORDS)).toBeInTheDocument()
    await waitFor(() => {
      expect(
        screen.queryAllByTestId('approval').some((each) => each.getAttribute('data-resource') === resource)
      ).toBe(false)
    })
  })
})
